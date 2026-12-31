//! Changing the bookmarks of a document: adding, naming, moving and deleting them.
use crate::edit::{self, Res};
use crate::{ACCENT, Folio, icons, links};
use eframe::egui::{self, Key, RichText, vec2};
use lopdf::{Dictionary, Document, Object, ObjectId, dictionary};
use std::collections::HashSet;

/// A bookmark in the order they are read. Everything below it in the tree follows with a larger depth.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Item {
    pub id: ObjectId,
    pub depth: usize,
    pub folded: bool,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Change {
    Rename,
    Up,
    Down,
    Out,
    In,
    Here,
    Delete,
}

fn dict(d: &Document, o: &Object) -> Option<Dictionary> {
    match o {
        Object::Reference(r) => d.get_dictionary(*r).ok().cloned(),
        o => o.as_dict().ok().cloned(),
    }
}

pub fn flat(d: &Document) -> Vec<Item> {
    fn walk(d: &Document, first: ObjectId, depth: usize, seen: &mut HashSet<ObjectId>, out: &mut Vec<Item>) {
        let to = |x: &Dictionary, k: &[u8]| x.get(k).ok().and_then(|o| o.as_reference().ok());
        let mut next = Some(first);
        // A damaged file may lead in circles.
        while let Some(id) = next.filter(|id| seen.insert(*id)) {
            let Ok(x) = d.get_dictionary(id) else { return };
            let count = x.get(b"Count").ok().map(|c| if let Object::Reference(r) = c { d.get_object(*r).unwrap_or(&Object::Null) } else { c });
            out.push(Item { id, depth, folded: count.and_then(|c| c.as_float().ok()).is_some_and(|n| n < 0.0) });
            if let Some(k) = to(x, b"First").filter(|_| depth < 40) { walk(d, k, depth + 1, seen, out); }
            next = to(x, b"Next");
        }
    }
    let mut out = vec![];
    let root = d.catalog().ok().and_then(|c| dict(d, c.get(b"Outlines").ok()?));
    if let Some(first) = root.and_then(|o| o.get(b"First").ok()?.as_reference().ok()) { walk(d, first, 0, &mut HashSet::new(), &mut out); }
    out
}

/// The end of a bookmark and everything below it.
fn end(v: &[Item], i: usize) -> usize {
    (i + 1..v.len()).find(|j| v[*j].depth <= v[i].depth).unwrap_or(v.len())
}

/// The bookmark before this one on the same level.
fn before(v: &[Item], i: usize) -> Option<usize> {
    (0..i).rev().take_while(|j| v[*j].depth >= v[i].depth).find(|j| v[*j].depth == v[i].depth)
}

pub fn can(v: &[Item], i: usize, c: Change) -> bool {
    match c {
        Change::Up | Change::In => before(v, i).is_some(),
        Change::Down => v.get(end(v, i)).is_some_and(|n| n.depth == v[i].depth),
        Change::Out => v[i].depth > 0,
        _ => true,
    }
}

/// Write the order and depth of all bookmarks. Everything else about them stays as it is.
fn link(d: &mut Document, v: &[Item]) -> Res<()> {
    let e = |e: lopdf::Error| e.to_string();
    let old = d.catalog().map_err(e)?.get(b"Outlines").and_then(|o| o.as_reference()).ok().filter(|r| d.get_dictionary(*r).is_ok());
    let root = match old {
        Some(r) => r,
        None => {
            let r = d.add_object(dictionary! { "Type" => "Outlines" });
            d.catalog_mut().map_err(e)?.set("Outlines", r);
            r
        }
    };
    // The place of the parent, if there is one.
    let above: Vec<Option<usize>> = (0..v.len()).map(|i| (0..i).rev().find(|j| v[*j].depth < v[i].depth)).collect();
    // How many bookmarks can be seen below each one, once it is open.
    let mut seen = vec![0i64; v.len() + 1];
    for i in (0..v.len()).rev() {
        let n = 1 + if v[i].folded { 0 } else { seen[i] };
        seen[above[i].unwrap_or(v.len())] += n;
    }
    let mut set = |id: ObjectId, me: Option<usize>, open: bool, count: i64| -> Res<()> {
        let kids: Vec<ObjectId> = (0..v.len()).filter(|i| above[*i] == me).map(|i| v[i].id).collect();
        let x = d.get_dictionary_mut(id).map_err(e)?;
        for k in [&b"First"[..], b"Last", b"Count"] { x.remove(k); }
        if let (Some(a), Some(z)) = (kids.first(), kids.last()) {
            x.set("First", *a);
            x.set("Last", *z);
            x.set("Count", if open { count } else { -count });
        }
        let parent = id;
        for (n, k) in kids.iter().enumerate() {
            let x = d.get_dictionary_mut(*k).map_err(e)?;
            x.set("Parent", parent);
            for (key, to) in [("Prev", n.checked_sub(1).map(|n| kids[n])), ("Next", kids.get(n + 1).copied())] {
                x.remove(key.as_bytes());
                if let Some(to) = to { x.set(key, to); }
            }
        }
        Ok(())
    };
    for (i, m) in v.iter().enumerate() { set(m.id, Some(i), !m.folded, seen[i])?; }
    set(root, None, true, seen[v.len()])
}

fn spot(d: &Document, page: usize, y: f32) -> Res<Object> {
    Ok(Object::Array(vec![edit::page(d, page)?.into(), "XYZ".into(), Object::Null, y.into(), Object::Null]))
}

/// Put a new bookmark after another one and what is below it, or first of all. `y` is in PDF units.
pub fn add(d: &mut Document, v: &[Item], after: Option<usize>, title: &str, page: usize, y: f32) -> Res<usize> {
    let mut v = v.to_vec();
    let dest = spot(d, page, y)?;
    let id = d.add_object(dictionary! { "Title" => lopdf::text_string(title), "Dest" => dest });
    let at = after.map_or(0, |i| end(&v, i));
    let depth = after.map_or(0, |i| v[i].depth);
    v.insert(at, Item { id, depth, folded: false });
    link(d, &v)?;
    Ok(at)
}

pub fn rename(d: &mut Document, id: ObjectId, title: &str) -> Res<()> {
    d.get_dictionary_mut(id).map_err(|e| e.to_string())?.set("Title", lopdf::text_string(title));
    Ok(())
}

pub fn aim(d: &mut Document, id: ObjectId, page: usize, y: f32) -> Res<()> {
    let dest = spot(d, page, y)?;
    let x = d.get_dictionary_mut(id).map_err(|e| e.to_string())?;
    x.remove(b"A");
    x.remove(b"SE");
    x.set("Dest", dest);
    Ok(())
}

/// Move or delete a bookmark with everything below it. Gives its new place.
pub fn change(d: &mut Document, v: &[Item], i: usize, c: Change) -> Res<Option<usize>> {
    if i >= v.len() || !can(v, i, c) { return Ok(Some(i)); }
    let (mut v, z) = (v.to_vec(), end(v, i));
    let mut at = Some(i);
    match c {
        Change::Up => {
            let b = before(&v, i).unwrap();
            v[b..z].rotate_left(i - b);
            at = Some(b);
        }
        Change::Down => {
            let e = end(&v, z);
            v[i..e].rotate_left(z - i);
            at = Some(i + e - z);
        }
        Change::In => {
            // It would vanish below a folded bookmark.
            let b = before(&v, i).unwrap();
            v[b].folded = false;
            v[i..z].iter_mut().for_each(|m| m.depth += 1);
        }
        Change::Out => {
            // It goes behind its old neighbors, so they keep their parent.
            let up = v[i].depth - 1;
            let e = (z..v.len()).find(|j| v[*j].depth <= up).unwrap_or(v.len());
            v[i..z].iter_mut().for_each(|m| m.depth -= 1);
            v[i..e].rotate_left(z - i);
            at = Some(i + e - z);
        }
        Change::Delete => {
            for m in v.drain(i..z) { d.objects.remove(&m.id); }
            at = None;
        }
        Change::Rename | Change::Here => {}
    }
    link(d, &v)?;
    Ok(at)
}

/// A name being typed: of a new bookmark, or of an old one.
pub struct Naming {
    pub at: Option<usize>,
    pub text: String,
    page: usize,
    y: f32,
    focus: bool,
}

impl Folio {
    /// The bookmarks as they are in the file, folded as they are on the screen.
    fn items(&self) -> Vec<Item> {
        self.nav.marks.iter().enumerate().map(|(i, m)| Item { id: m.id, depth: m.depth, folded: self.folded.contains(&i) }).collect()
    }

    /// The top of the window or of the marked text, as a page and a height in PDF units.
    fn here(&self) -> (usize, f32) {
        let (p, at) = match self.sel.and_then(|(p, a, b)| Some((p, self.lines(p, a, b).first().copied()?))) {
            Some((p, r)) => (p, [r[0], r[1] - 6.0]),
            None => (self.cur, self.spot(self.cur, egui::Pos2::ZERO, 1.0).at(egui::pos2(0.0, self.top.max(0.0)))),
        };
        (p, (self.pages[p].1.inverse() * hayro::kurbo::Point::new(at[0] as f64, at[1] as f64)).y as f32)
    }

    pub fn new_bookmark(&mut self) {
        if self.pages.is_empty() || self.nav_ver != self.ver { return; }
        self.commit_text();
        let (page, y) = self.here();
        let text = self.copied().map(|s| s.split_whitespace().take(12).collect::<Vec<_>>().join(" ")).filter(|s| !s.is_empty());
        (self.sidebar, self.contents) = (true, true);
        self.naming = Some(Naming { at: None, text: text.unwrap_or_else(|| format!("Page {}", page + 1)), page, y, focus: true });
    }

    fn change_outline(&mut self, f: impl FnOnce(&mut Document, &[Item]) -> Res<Option<usize>>) {
        // The list on the screen has to be the one in the file.
        if self.nav_ver != self.ver { return; }
        if self.nav.failed {
            self.msg = "The bookmarks of this PDF could not be read, so they are left as they are.".into();
            return;
        }
        let (v, old, mut at) = (self.items(), self.ver, None);
        self.arrange(|d| {
            // Bookmarks that are not on the list would be cut off from the file.
            if flat(d).len() != v.len() {
                return Err("The bookmarks of this PDF could not all be read, so they are left as they are.".into());
            }
            f(d, &v).map(|i| at = i)
        });
        if self.ver != old { (self.bookmark, self.refold) = (at, true); }
    }

    pub fn change_bookmark(&mut self, i: usize, c: Change) {
        let Some(m) = self.nav.marks.get(i) else { return };
        let id = m.id;
        match c {
            Change::Rename => self.naming = Some(Naming { at: Some(i), text: m.title.clone(), page: 0, y: 0.0, focus: true }),
            Change::Here => {
                let (p, y) = self.here();
                self.change_outline(|d, _| aim(d, id, p, y).map(|_| Some(i)));
            }
            c => self.change_outline(|d, v| change(d, v, i, c)),
        }
    }

    fn commit_name(&mut self) {
        let Some(n) = self.naming.take() else { return };
        let title = n.text.trim();
        if title.is_empty() { return; }
        match n.at {
            Some(i) => {
                let Some(id) = self.nav.marks.get(i).filter(|m| m.title != title).map(|m| m.id) else { return };
                self.change_outline(|d, _| rename(d, id, title).map(|_| Some(i)));
            }
            None => {
                // After the chosen one, or where its page belongs.
                let page = |m: &links::Mark| if let Some(links::Target::Page(p, _)) = m.to { Some(p) } else { None };
                let marks = self.nav.marks.iter().enumerate().filter(|m| m.1.depth == 0);
                let after = self.bookmark.or_else(|| marks.filter(|(_, m)| page(m).is_some_and(|p| p <= n.page)).last().map(|m| m.0));
                self.change_outline(|d, v| add(d, v, after, title, n.page, n.y).map(Some));
            }
        }
    }

    /// The field for a name. Leaving it keeps what was typed.
    pub fn name_field(&mut self, ui: &mut egui::Ui) {
        let Some(n) = &mut self.naming else { return };
        let te = ui.add(egui::TextEdit::singleline(&mut n.text).desired_width(ui.available_width() - 4.0));
        if std::mem::take(&mut n.focus) {
            te.request_focus();
            // All of it is marked, so typing replaces it.
            if let Some(mut s) = egui::TextEdit::load_state(ui.ctx(), te.id) {
                let all = egui::text::CCursorRange::two(egui::text::CCursor::new(0), egui::text::CCursor::new(n.text.chars().count()));
                s.cursor.set_char_range(Some(all));
                s.store(ui.ctx(), te.id);
            }
        } else if te.lost_focus() {
            if ui.input(|i| i.key_pressed(Key::Escape)) { self.naming = None; } else { self.commit_name(); }
        }
    }

    /// The heading of the list, and what can be done with the chosen bookmark.
    pub fn contents_top(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label(RichText::new("Contents").size(15.0).strong());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if icons::button(ui, icons::ADD, "Add bookmark", "Ctrl+B: for this place, named after the marked text", false).clicked() { self.new_bookmark(); }
            });
        });
        let v = self.items();
        if let Some(i) = self.bookmark.filter(|i| *i < v.len()) {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing = vec2(1.0, 0.0);
                for (icon, name, hint, c) in CHANGES {
                    ui.add_enabled_ui(can(&v, i, c), |ui| if icons::button(ui, icon, name, hint, false).clicked() { self.change_bookmark(i, c); });
                }
            });
        }
        ui.add_space(4.0);
        if self.naming.as_ref().is_some_and(|n| n.at.is_none()) {
            self.name_field(ui);
            ui.add_space(4.0);
        }
        if v.is_empty() && self.nav_ver == self.ver && self.naming.is_none() {
            ui.label(RichText::new("No bookmarks yet. Press + to add one for the place you are reading.").weak());
        }
    }

    /// The same choices on a right click.
    pub fn bookmark_menu(&self, ui: &mut egui::Ui, i: usize) -> Option<Change> {
        let v = self.items();
        ui.label(RichText::new(&self.nav.marks[i].title).color(ACCENT).small());
        let mut c = None;
        for (_, name, _, what) in CHANGES {
            if ui.add_enabled(can(&v, i, what), egui::Button::new(name)).clicked() { c = Some(what); }
        }
        c
    }
}

const CHANGES: [(icons::Icon, &str, &str, Change); 7] = [
    (icons::EDIT, "Rename bookmark", "", Change::Rename),
    (icons::UP, "Move bookmark up", "", Change::Up),
    (icons::DOWN, "Move bookmark down", "", Change::Down),
    (icons::LEFT, "One level out", "", Change::Out),
    (icons::RIGHT, "One level in", "Put it below the one before it", Change::In),
    (icons::AIM, "Point to this place", "Let the bookmark lead to what you are reading now", Change::Here),
    (icons::DELETE, "Delete bookmark", "With everything below it. The pages stay", Change::Delete),
];
