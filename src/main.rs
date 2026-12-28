#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
//! Folio: a small, fast PDF viewer and editor.
mod convert;
mod dialogs;
mod edit;
mod engine;
mod forms;
mod links;
mod ocr;
mod pick;
mod print;
mod redact;
mod retype;
mod sign;
mod store;
mod uninstall;
mod update;
mod word;

use eframe::egui::{self, Color32, Key, Modifiers, Pos2, Rect, RichText, Sense, Stroke, Vec2, pos2, vec2};
use edit::Mark;
use engine::{Ch, Data, Job, Kind, Out, Queue};
use hayro::kurbo::Affine;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};

const COLORS: [[u8; 3]; 5] = [[255, 214, 64], [122, 220, 130], [98, 178, 255], [240, 80, 80], [30, 30, 34]];
const ACCENT: Color32 = Color32::from_rgb(18, 156, 116);
type Bytes = Arc<Vec<u8>>;

#[derive(Clone, Copy, PartialEq)]
enum Tool {
    Select,
    Highlight,
    Pen,
    Rect,
    Text,
    Cover,
    /// Change text that is already in the PDF.
    Edit,
    /// Mark content to be removed for good.
    Redact,
}

/// A line of the PDF while it is being changed.
struct Editing {
    page: usize,
    line: retype::Line,
    text: String,
    size: f32,
    color: [u8; 3],
    focus: bool,
}

enum Next {
    Close,
    Open(Vec<PathBuf>),
}

struct Folio {
    queue: Queue,
    rx: Receiver<Out>,
    pending: HashSet<(usize, Kind)>,
    ver: u64,
    bytes: Option<Bytes>,
    path: Option<PathBuf>,
    pages: Vec<([f32; 2], Affine)>,
    tex: HashMap<(usize, Kind), (u64, u32, egui::TextureHandle)>,
    text: HashMap<usize, Vec<Ch>>,
    undo: Vec<Bytes>,
    redo: Vec<Bytes>,
    dirty: bool,
    zoom: f32,
    fit: bool,
    night: bool,
    sidebar: bool,
    cur: usize,
    goto: Option<usize>,
    /// How far down the page to go, in page points.
    goto_y: f32,
    /// How far down the current page the view starts.
    top: f32,
    /// Places left by following a link or bookmark.
    back: Vec<(usize, f32)>,
    nav: links::Nav,
    nav_rx: Option<Receiver<(u64, links::Nav)>>,
    /// The version of the document that `nav` was read from.
    nav_ver: u64,
    contents: bool,
    title: String,
    /// Reopen PDFs where they were left.
    remember: bool,
    /// The place last written down, and when.
    kept: Option<store::Place>,
    kept_at: f64,
    update: Option<update::State>,
    update_rx: Option<Receiver<update::State>>,
    /// Areas waiting to be redacted.
    marks: Vec<(usize, [f32; 4])>,
    redacting: Option<Receiver<(u64, edit::Res<(Vec<u8>, redact::Report)>)>>,
    /// Ask for a new file name, so the original is not replaced by accident.
    redacted: bool,
    filling: Option<sign::Filling>,
    making: Option<sign::Making>,
    placing: Option<sign::Placing>,
    /// The signature, kept only while Folio is open.
    signature: Option<(egui::TextureHandle, image::RgbaImage)>,
    /// Height of the view, in page points.
    view: f32,
    folded: HashSet<usize>,
    goto_text: String,
    tool: Tool,
    color: usize,
    sel: Option<(usize, usize, usize)>,
    drag: Vec<[f32; 2]>,
    drag_page: usize,
    typing: Option<(usize, [f32; 2], String)>,
    size: f32,
    editing: Option<Editing>,
    /// Lines that can be changed, for the pages looked at so far.
    editable: HashMap<usize, Vec<retype::Line>>,
    /// The document as the editing library sees it, and its version.
    parsed: Option<(u64, Result<lopdf::Document, String>)>,
    find_open: bool,
    find: String,
    hits: Vec<(usize, usize, usize)>,
    hit: usize,
    msg: String,
    next: Option<Next>,
    closing: bool,
    pick: pick::Pick,
    dialog: Option<dialogs::Dialog>,
    work: Option<dialogs::Work>,
    ctx: egui::Context,
}

impl Folio {
    fn new(ctx: &egui::Context, file: Option<PathBuf>) -> Self {
        theme(ctx);
        let queue: Queue = Default::default();
        let (tx, rx) = channel();
        for _ in 0..3 {
            let (q, t, c) = (queue.clone(), tx.clone(), ctx.clone());
            std::thread::spawn(move || engine::worker(q, t, c));
        }
        let mut s = Self {
            queue,
            rx,
            pending: HashSet::new(),
            ver: 0,
            bytes: None,
            path: None,
            pages: vec![],
            tex: HashMap::new(),
            text: HashMap::new(),
            undo: vec![],
            redo: vec![],
            dirty: false,
            zoom: 1.0,
            fit: true,
            night: false,
            sidebar: true,
            cur: 0,
            goto: None,
            goto_y: 0.0,
            top: 0.0,
            back: vec![],
            nav: Default::default(),
            nav_rx: None,
            nav_ver: 0,
            contents: false,
            title: "Folio".into(),
            remember: store::remembers(&store::folder()),
            kept: None,
            kept_at: 0.0,
            update: None,
            update_rx: None,
            marks: vec![],
            redacting: None,
            redacted: false,
            filling: None,
            making: None,
            placing: None,
            signature: None,
            view: 400.0,
            folded: HashSet::new(),
            goto_text: String::new(),
            tool: Tool::Select,
            color: 0,
            sel: None,
            drag: vec![],
            drag_page: 0,
            typing: None,
            size: 14.0,
            editing: None,
            editable: HashMap::new(),
            parsed: None,
            find_open: false,
            find: String::new(),
            hits: vec![],
            hit: 0,
            msg: String::new(),
            next: None,
            closing: false,
            pick: Default::default(),
            dialog: None,
            work: None,
            ctx: ctx.clone(),
        };
        if let Some(p) = file {
            s.open_any(vec![p]);
        }
        s
    }

    /// Open a PDF, or turn pictures or a Word file into a new one.
    fn open_any(&mut self, files: Vec<PathBuf>) {
        let Some(first) = files.first() else { return };
        if convert::is(first, convert::IMAGES) || convert::is(first, convert::WORD) {
            let ctx = self.ctx.clone();
            self.import(&ctx, files);
        } else {
            self.open(&first.clone());
            self.windows(&files[1..]);
        }
    }

    /// Open each PDF in a window of its own. Every window is a separate program, so one cannot disturb another.
    fn windows(&mut self, files: &[PathBuf]) {
        for f in files.iter().filter(|f| convert::is(f, &["pdf"])).take(20) { self.window(Some(f)); }
    }

    fn window(&mut self, f: Option<&Path>) {
        #[cfg(test)]
        self.msg.push_str(&format!("[window {}]", f.map_or("empty".into(), |f| f.file_name().unwrap().to_string_lossy().into_owned())));
        #[cfg(not(test))]
        if let Err(e) = std::env::current_exe().and_then(|exe| std::process::Command::new(exe).args(f).spawn()) {
            self.msg = format!("Could not open another window: {e}");
        }
    }

    fn ask_windows(&mut self) {
        if let Some(f) = rfd::FileDialog::new().add_filter("PDF", &["pdf"]).pick_files() { self.windows(&f); }
    }

    /// Write down where this PDF is being read. Not on every move, as the file is on disk.
    fn keep_place(&mut self, now: f64, at_once: bool) {
        let Some(p) = self.path.clone().filter(|_| self.remember && self.goto.is_none() && !self.pages.is_empty()) else { return };
        let at = store::Place { page: self.cur, top: self.top.max(0.0).round(), zoom: (!self.fit).then_some(self.zoom) };
        if self.kept == Some(at) { return; }
        if !at_once && now - self.kept_at < 2.0 {
            self.ctx.request_repaint_after(std::time::Duration::from_secs(2));
            return;
        }
        store::keep(&store::folder(), &p, at);
        (self.kept, self.kept_at) = (Some(at), now);
    }

    fn check_update(&mut self, r: Option<update::Release>) {
        let (tx, rx) = channel();
        let ctx = self.ctx.clone();
        self.update = Some(match &r { Some(r) => update::State::Fetching(r.clone()), None => update::State::Asking });
        std::thread::spawn(move || {
            let dir = store::folder();
            let _ = tx.send(match r { Some(r) => update::install(&dir, &r), None => update::ask(&dir) });
            ctx.request_repaint();
        });
        self.update_rx = Some(rx);
    }

    fn update_window(&mut self, ctx: &egui::Context) {
        if let Some(s) = self.update_rx.as_ref().and_then(|r| r.try_recv().ok()) { (self.update, self.update_rx) = (Some(s), None); }
        let Some(s) = &self.update else { return };
        let (mut close, mut get) = (false, None);
        egui::Modal::new(egui::Id::unique("update")).frame(dialogs::card(ctx)).show(ctx, |ui| {
            use update::State::*;
            ui.set_width(340.0);
            ui.heading("Update");
            ui.label(RichText::new(format!("This is Folio {}", update::VERSION)).weak());
            ui.add_space(8.0);
            let busy = matches!(s, Asking | Fetching(_));
            match s {
                Asking => _ = ui.label("Asking GitHub for the newest version…"),
                Newest => _ = ui.label("You have the newest version."),
                Found(r) => _ = ui.label(format!("Folio {} is available ({} MB).", r.version, r.size.div_ceil(1 << 20))),
                Fetching(r) => _ = ui.label(format!("Downloading Folio {}…", r.version)),
                Installed(v) => _ = ui.label(format!("Folio {v} is installed. It starts the next time you open Folio.")),
                Failed(e) => _ = ui.colored_label(Color32::from_rgb(200, 60, 50), e),
            }
            if busy { ui.spinner(); }
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if let Found(r) = s && ui.add(egui::Button::new(RichText::new("Download and install").color(Color32::WHITE)).fill(ACCENT)).clicked() { get = Some(r.clone()); }
                if !busy && (ui.button("Close").clicked() || ui.input(|i| i.key_pressed(Key::Escape))) { close = true; }
            });
        });
        if close { self.update = None; }
        if get.is_some() { self.check_update(get); }
    }

    fn open(&mut self, p: &Path) {
        self.keep_place(0.0, true);
        match std::fs::read(p) {
            Ok(b) => {
                if self.show(Arc::new(b)) {
                    self.path = Some(p.to_owned());
                    (self.undo, self.redo, self.dirty) = (vec![], vec![], false);
                    (self.cur, self.goto, self.msg) = (0, Some(0), String::new());
                    (self.fit, self.kept) = (true, None);
                    if let Some(at) = store::place(&store::folder(), p).filter(|_| self.remember) {
                        let n = at.page.min(self.pages.len() - 1);
                        (self.goto, self.goto_y) = (Some(n), at.top.clamp(0.0, self.pages[n].0[1]));
                        if let Some(z) = at.zoom { (self.fit, self.zoom) = (false, z.clamp(0.2, 5.0)); }
                    }
                    self.back.clear();
                    self.redacted = false;
                    self.folded.clear();
                    self.nav = Default::default();
                }
            }
            Err(e) => self.msg = format!("Could not open the file: {e}"),
        }
    }

    /// Display a new version of the document.
    fn show(&mut self, b: Bytes) -> bool {
        match engine::page_info(&b) {
            Ok(p) if !p.is_empty() => {
                self.pages = p;
                self.ver += 1;
                self.bytes = Some(b.clone());
                // Reading a large file takes a moment, so it happens beside the window.
                let (tx, rx) = channel();
                let (ver, bytes, ctx) = (self.ver, b.clone(), self.ctx.clone());
                std::thread::spawn(move || {
                    let nav = std::panic::catch_unwind(|| links::read(&bytes)).unwrap_or_default();
                    let _ = tx.send((ver, nav));
                    ctx.request_repaint();
                });
                self.nav_rx = Some(rx);
                self.pending.clear();
                self.text.clear();
                (self.sel, self.typing, self.editing, self.parsed) = (None, None, None, None);
                (self.filling, self.placing) = (None, None);
                self.marks.clear();
                self.editable.clear();
                self.drag.clear();
                self.hits.clear();
                let mut g = self.queue.0.lock().unwrap();
                (g.ver, g.bytes) = (self.ver, Some(b));
                g.jobs.clear();
                drop(g);
                self.queue.1.notify_all();
                self.cur = self.cur.min(self.pages.len() - 1);
                true
            }
            Ok(_) => {
                self.msg = "This PDF has no pages.".into();
                false
            }
            Err(e) => {
                self.msg = e;
                false
            }
        }
    }

    fn edit(&mut self, f: impl FnOnce(&mut lopdf::Document) -> edit::Res<()>) {
        let Some(old) = self.bytes.clone() else { return };
        let new = edit::load(&old).and_then(|mut d| f(&mut d).and_then(|_| edit::save(&mut d)));
        self.accept(old, new);
    }

    /// Marked areas still hold their content, so the file must not leave Folio like this.
    fn marked(&mut self) -> bool {
        let some = !self.marks.is_empty() || self.redacting.is_some();
        if some { self.msg = "Nothing has been removed yet. Press Remove or Clear marks in the Redact tool first.".into(); }
        some
    }

    fn redact(&mut self) {
        let Some(b) = self.bytes.clone().filter(|_| !self.marks.is_empty() && self.redacting.is_none()) else { return };
        let (tx, rx) = channel();
        let (ver, marks, ctx) = (self.ver, self.marks.clone(), self.ctx.clone());
        std::thread::spawn(move || {
            let r = std::panic::catch_unwind(|| redact::redact(&b, &marks)).unwrap_or_else(|_| Err("This PDF could not be redacted, so nothing was changed.".into()));
            let _ = tx.send((ver, r));
            ctx.request_repaint();
        });
        self.redacting = Some(rx);
    }

    fn redaction_done(&mut self, ver: u64, r: edit::Res<(Vec<u8>, redact::Report)>) {
        let Some(old) = self.bytes.clone() else { return };
        if ver != self.ver {
            self.msg = "The document changed in the meantime, so nothing was removed.".into();
            return;
        }
        let (b, rep) = match r {
            Ok(x) => x,
            Err(e) => { self.msg = e; return; }
        };
        self.accept(old, Ok(b));
        if self.ver == ver { return; }
        self.redacted = true;
        let list = |v: &[usize]| {
            let n: Vec<_> = v.iter().take(8).map(|p| (p + 1).to_string()).collect();
            format!("{} {}{}", if v.len() == 1 { "page" } else { "pages" }, n.join(", "), if v.len() > 8 { "…" } else { "" })
        };
        self.msg = "Removed for good.".into();
        if !rep.again.is_empty() { self.msg += &format!(" The same text is still on {}.", list(&rep.again)); }
        if !rep.pictures.is_empty() { self.msg += &format!(" Turned into a picture: {}.", list(&rep.pictures)); }
        if rep.notes > 0 { self.msg += &format!(" Notes, links or fields removed: {}.", rep.notes); }
        if rep.attachments { self.msg += " Attached files were not checked."; }
    }

    /// Show a changed document and remember the old one for undo.
    fn accept(&mut self, old: Bytes, new: edit::Res<Vec<u8>>) {
        match new {
            Ok(b) => {
                if self.show(Arc::new(b)) {
                    self.undo.push(old);
                    if self.undo.len() > 30 {
                        self.undo.remove(0);
                    }
                    self.redo.clear();
                    self.dirty = true;
                    self.msg.clear();
                }
            }
            Err(e) => self.msg = e,
        }
    }

    fn step(&mut self, back: bool) {
        let from = if back { &mut self.undo } else { &mut self.redo };
        let (Some(b), Some(now)) = (from.pop(), self.bytes.clone()) else { return };
        if back { self.redo.push(now) } else { self.undo.push(now) }
        self.show(b);
        self.dirty = true;
    }

    fn save(&mut self, ask: bool) -> bool {
        if self.marked() { return false; }
        let Some(b) = self.bytes.clone() else { return false };
        let p = match (&self.path, ask) {
            (Some(p), false) if !self.redacted => Some(p.clone()),
            (Some(p), _) if self.redacted => {
                let n = p.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                dialog().set_file_name(format!("{n}-redacted.pdf")).save_file()
            }
            _ => dialog().set_file_name("document.pdf").save_file(),
        };
        let Some(p) = p else { return false };
        // Write next to the target first, so a failed save never damages the original.
        let tmp = p.with_extension("pdf.folio-tmp");
        match std::fs::write(&tmp, &b[..]).and_then(|_| std::fs::rename(&tmp, &p)) {
            Ok(_) => {
                self.msg = "Saved".into();
                self.path = Some(p);
                self.dirty = false;
                self.redacted = false;
                true
            }
            Err(e) => {
                let _ = std::fs::remove_file(&tmp);
                self.msg = format!("Could not save: {e}");
                false
            }
        }
    }

    fn request(&mut self, page: usize, kind: Kind, scale: f32) {
        if self.pending.insert((page, kind)) {
            let j = Job { page, kind, scale, invert: self.night };
            let mut g = self.queue.0.lock().unwrap();
            if kind == Kind::Page { g.jobs.push_front(j) } else { g.jobs.push_back(j) }
            drop(g);
            self.queue.1.notify_one();
        }
    }

    fn texture(&mut self, page: usize, kind: Kind, scale: f32) -> Option<egui::TextureId> {
        let key = (scale * 1000.0) as u32 * 2 + self.night as u32;
        let t = self.tex.get(&(page, kind)).map(|t| (t.0 == self.ver && t.1 == key, t.2.id()));
        if !t.is_some_and(|t| t.0) {
            self.request(page, kind, scale);
        }
        t.map(|t| t.1)
    }

    fn receive(&mut self, ctx: &egui::Context) {
        if let Some((v, r)) = self.redacting.as_ref().and_then(|r| r.try_recv().ok()) {
            self.redacting = None;
            self.redaction_done(v, r);
        }
        if let Some((v, n)) = self.nav_rx.as_ref().and_then(|r| r.try_recv().ok())
            && v == self.ver
        {
            if self.nav.marks.len() != n.marks.len() {
                self.folded = n.marks.iter().enumerate().filter(|(_, m)| m.folded).map(|m| m.0).collect();
            }
            (self.nav, self.nav_ver, self.nav_rx) = (n, v, None);
        }
        while let Ok(o) = self.rx.try_recv() {
            if o.ver != self.ver {
                continue;
            }
            let k = (o.job.page, o.job.kind);
            match o.data {
                Data::Image(i) => {
                    let key = (o.job.scale * 1000.0) as u32 * 2 + o.job.invert as u32;
                    let t = ctx.load_texture("page", i, egui::TextureOptions::LINEAR);
                    self.tex.insert(k, (o.ver, key, t));
                    self.pending.remove(&k);
                }
                Data::Text(t) => {
                    self.text.insert(o.job.page, t);
                    self.search();
                }
                Data::Failed => self.msg = format!("Page {} could not be drawn.", o.job.page + 1),
            }
        }
    }

    fn search(&mut self) {
        self.hits.clear();
        let q: Vec<char> = self.find.to_lowercase().chars().collect();
        if q.is_empty() {
            return;
        }
        for p in 0..self.pages.len() {
            let Some(t) = self.text.get(&p) else { continue };
            let hay: Vec<(char, usize)> = t
                .iter()
                .enumerate()
                .flat_map(|(i, c)| c.s.to_lowercase().chars().map(move |c| (if c == '\n' { ' ' } else { c }, i)).collect::<Vec<_>>())
                .collect();
            for w in hay.windows(q.len()) {
                if w.iter().zip(&q).all(|(a, b)| a.0 == *b) {
                    self.hits.push((p, w[0].1, w[q.len() - 1].1));
                }
            }
        }
        self.hit = self.hit.min(self.hits.len().saturating_sub(1));
    }

    fn jump(&mut self, by: isize) {
        if !self.hits.is_empty() {
            self.hit = (self.hit as isize + by).rem_euclid(self.hits.len() as isize) as usize;
            self.goto = Some(self.hits[self.hit].0);
        }
    }

    fn link_at(&self, p: usize, at: [f32; 2]) -> Option<&links::Link> {
        let tf = self.pages[p].1;
        let list = self.nav.links.get(&p).filter(|_| self.nav_ver == self.ver)?;
        list.iter().rev().find(|l| {
            let r = links::on_screen(l.r, tf);
            at[0] >= r[0] && at[0] <= r[2] && at[1] >= r[1] && at[1] <= r[3]
        })
    }

    fn follow(&mut self, to: links::Target) {
        match to {
            links::Target::Page(p, spot) if p < self.pages.len() => {
                self.back.push((self.cur, self.top));
                let y = spot.map_or(0.0, |s| (self.pages[p].1 * hayro::kurbo::Point::new(s[0] as f64, s[1] as f64)).y as f32);
                (self.goto, self.goto_y) = (Some(p), y.clamp(0.0, self.pages[p].0[1]));
            }
            links::Target::Page(..) => self.msg = "This link leads to a page that is not here.".into(),
            links::Target::Web(u) => self.msg = if links::open(&u) { format!("Opened {u}") } else { "The link could not be opened.".into() },
            links::Target::Blocked(s) => self.msg = format!("Folio does not open this kind of link: {s}"),
        }
    }

    fn go_back(&mut self) {
        if let Some((p, y)) = self.back.pop() {
            (self.goto, self.goto_y) = (Some(p.min(self.pages.len().saturating_sub(1))), y);
        }
    }

    /// One rectangle per line for a run of characters.
    fn lines(&self, p: usize, a: usize, b: usize) -> Vec<[f32; 4]> {
        let mut out: Vec<[f32; 4]> = vec![];
        let Some(t) = self.text.get(&p) else { return out };
        for c in &t[a.min(b)..=a.max(b).min(t.len().saturating_sub(1))] {
            match out.last_mut() {
                Some(l) if (l[1] - c.r[1]).abs() < (l[3] - l[1]) * 0.5 && c.r[0] >= l[0] => {
                    l[2] = l[2].max(c.r[2]);
                    l[1] = l[1].min(c.r[1]);
                    l[3] = l[3].max(c.r[3]);
                }
                _ => out.push(c.r),
            }
        }
        out.retain(|r| r[2] - r[0] > 0.5);
        out
    }

    fn nearest(&self, p: usize, at: [f32; 2]) -> Option<usize> {
        let d = |c: &Ch| {
            let dx = (c.r[0] - at[0]).max(at[0] - c.r[2]).max(0.0);
            let dy = (c.r[1] - at[1]).max(at[1] - c.r[3]).max(0.0);
            dx + dy * 8.0
        };
        let t = self.text.get(&p)?;
        (0..t.len()).min_by(|a, b| d(&t[*a]).total_cmp(&d(&t[*b])))
    }

    fn copied(&self) -> Option<String> {
        let (p, a, b) = self.sel?;
        Some(self.text.get(&p)?.get(a.min(b)..=a.max(b))?.iter().map(|c| c.s.as_str()).collect())
    }

    fn ask_open(&mut self) {
        let all: Vec<&str> = [&["pdf"][..], convert::IMAGES, convert::WORD].concat();
        let pick = rfd::FileDialog::new().add_filter("PDF, pictures and Word files", &all).add_filter("PDF", &["pdf"]);
        // More than one PDF: the first opens here, the others in windows of their own.
        if let Some(p) = pick.pick_files() { self.request_open(p); }
    }

    fn request_open(&mut self, p: Vec<PathBuf>) {
        self.commit_text();
        if self.dirty { self.next = Some(Next::Open(p)) } else { self.open_any(p) }
    }

    /// The lines of a page that can be changed. Read once per page.
    fn editable(&mut self, p: usize) -> &[retype::Line] {
        if !self.editable.contains_key(&p) {
            let Some(b) = self.bytes.clone() else { return &[] };
            if self.parsed.as_ref().is_none_or(|d| d.0 != self.ver) {
                self.parsed = Some((self.ver, edit::load(&b)));
            }
            let read = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let d = self.parsed.as_ref().unwrap().1.as_ref().map_err(|e| e.clone())?;
                retype::sheet(d, &b, p).map(|s| s.lines())
            }));
            let lines = read.unwrap_or_else(|_| Err("The text on this page could not be read.".into()));
            let lines = lines.unwrap_or_else(|e| {
                self.msg = e;
                vec![]
            });
            self.editable.insert(p, lines);
        }
        &self.editable[&p]
    }

    fn line_at(&mut self, p: usize, at: [f32; 2]) -> Option<retype::Line> {
        let hit = |l: &&retype::Line| at[0] >= l.r[0] - 2.0 && at[0] <= l.r[2] + 2.0 && at[1] >= l.r[1] && at[1] <= l.r[3];
        self.editable(p).iter().rev().find(hit).cloned()
    }

    fn start_edit(&mut self, p: usize, at: [f32; 2]) {
        self.msg.clear();
        match self.line_at(p, at) {
            Some(line) => self.editing = Some(Editing { page: p, text: line.text.clone(), size: line.size, color: line.color, line, focus: true }),
            None if self.editable(p).is_empty() && self.msg.is_empty() => self.msg = "This page has no text that can be changed. A scan is a picture: use Cover and Text instead.".into(),
            None => {}
        }
    }

    fn change_line(&mut self, e: Editing, shift: [f32; 2]) {
        let Some(old) = self.bytes.clone() else { return };
        if e.text.trim_end() == e.line.text && e.size == e.line.size && e.color == e.line.color && shift == [0.0; 2] { return; }
        let tf = self.pages[e.page].1;
        let c = retype::Change { text: &e.text, size: e.size, color: e.color, shift };
        let run = || retype::change(&old, e.page, tf, &e.line, &c);
        let new = std::panic::catch_unwind(std::panic::AssertUnwindSafe(run)).unwrap_or_else(|_| Err("This line could not be changed.".into()));
        let lost = new.as_ref().map_or(0, |n| n.1);
        self.accept(old.clone(), new.map(|n| n.0));
        if lost > 0 {
            self.msg = format!("{lost} letter{} not in the PDF's own font, so a similar font was used.", if lost == 1 { " is" } else { "s are" });
        }
    }

    fn commit_text(&mut self) {
        self.commit_field();
        self.commit_signature();
        if let Some(e) = self.editing.take() {
            self.change_line(e, [0.0; 2]);
        }
        if let Some((p, at, s)) = self.typing.take() {
            if !s.trim().is_empty() {
                self.apply(p, Mark::Text(at, s, self.size));
            }
        }
    }

    fn apply(&mut self, p: usize, m: Mark) {
        let (tf, c) = (self.pages[p].1, COLORS[self.color].map(|v| v as f32 / 255.0));
        self.edit(|d| edit::mark(d, p, tf, &m, c));
    }

    fn keys(&mut self, ctx: &egui::Context) {
        if self.dialog.is_some() || self.work.is_some() || self.next.is_some() || self.making.is_some() || self.update.is_some() { return; }
        let hit = |m, k| ctx.input_mut(|i| i.consume_key(m, k));
        let (c, cs) = (Modifiers::COMMAND, Modifiers::COMMAND | Modifiers::SHIFT);
        if hit(c, Key::N) { self.window(None); }
        if hit(cs, Key::S) { self.commit_text(); self.save(true); }
        if hit(c, Key::S) { self.commit_text(); self.save(false); }
        if hit(cs, Key::O) { self.ask_windows(); }
        if hit(c, Key::O) { self.ask_open(); }
        if self.bytes.is_none() { return; }
        if hit(c, Key::P) { self.commit_text(); if !self.marked() { self.open_print(); } }
        if hit(c, Key::F) { self.find_open = true; }
        if hit(c, Key::Plus) || hit(c, Key::Equals) { self.set_zoom(self.zoom * 1.2); }
        if hit(c, Key::Minus) { self.set_zoom(self.zoom / 1.2); }
        if hit(c, Key::Num0) { self.fit = true; }
        if hit(Modifiers::NONE, Key::Escape) {
            // The first Escape only leaves the line being changed.
            if self.editing.take().is_some() || self.filling.take().is_some() || self.placing.take().is_some() { return; }
            (self.typing, self.sel, self.find_open, self.tool) = (None, None, false, Tool::Select);
        }
        if ctx.memory(|m| m.focused().is_some()) { return; }
        if hit(Modifiers::NONE, Key::Enter) { self.commit_signature(); }
        if hit(Modifiers::ALT, Key::ArrowLeft) { self.go_back(); }
        if hit(cs, Key::Z) || hit(c, Key::Y) { self.step(false); }
        if hit(c, Key::Z) { self.step(true); }
        if ctx.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::Copy))) {
            if let Some(s) = self.copied() { ctx.copy_text(s); }
        }
        let last = self.pages.len().saturating_sub(1);
        if hit(Modifiers::NONE, Key::PageDown) { self.goto = Some((self.cur + 1).min(last)); }
        if hit(Modifiers::NONE, Key::PageUp) { self.goto = Some(self.cur.saturating_sub(1)); }
        if hit(Modifiers::NONE, Key::Home) { self.goto = Some(0); }
        if hit(Modifiers::NONE, Key::End) { self.goto = Some(last); }
        for (k, t) in [(Key::V, Tool::Select), (Key::H, Tool::Highlight), (Key::P, Tool::Pen), (Key::R, Tool::Rect), (Key::T, Tool::Text), (Key::W, Tool::Cover), (Key::E, Tool::Edit), (Key::X, Tool::Redact)] {
            if hit(Modifiers::NONE, k) { self.tool = t; }
        }
    }

    fn set_zoom(&mut self, z: f32) {
        self.zoom = z.clamp(0.2, 5.0);
        self.fit = false;
        self.goto = Some(self.cur);
    }

    fn toolbar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_centered(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            let some = self.bytes.is_some();
            ui.menu_button("File", |ui| {
                if ui.button("Open…").on_hover_text("Ctrl+O. Also turns a picture or Word file into a PDF").clicked() { self.ask_open(); }
                if ui.button("New from pictures…").clicked() {
                    if let Some(f) = rfd::FileDialog::new().add_filter("Pictures", convert::IMAGES).pick_files() { self.request_open(f); }
                }
                if ui.button("New window").on_hover_text("Ctrl+N").clicked() { self.window(None); }
                if ui.button("Open in new window…").on_hover_text("Ctrl+Shift+O. Choose one or more PDFs, each gets its own window").clicked() { self.ask_windows(); }
                ui.separator();
                if ui.checkbox(&mut self.remember, "Reopen where I left off").on_hover_text("Turning this off also deletes the places kept so far").changed() {
                    store::set_remember(&store::folder(), self.remember);
                    self.kept = None;
                }
                if ui.button("Delete cache").on_hover_text("Forget where each PDF was left. Your PDFs are not touched").clicked() {
                    let n = store::clear(&store::folder());
                    // Not written again until the page is moved.
                    self.msg = format!("Cache deleted: {n} remembered {}.", if n == 1 { "place" } else { "places" });
                }
                if ui.button("Check for updates…").clicked() { self.check_update(None); }
                if !some { return; }
                ui.separator();
                if ui.button("Save").on_hover_text("Ctrl+S").clicked() { self.commit_text(); self.save(false); }
                if ui.button("Save as…").on_hover_text("Ctrl+Shift+S").clicked() { self.commit_text(); self.save(true); }
            });
            if !some { return; }
            ui.menu_button("Page", |ui| {
                let (n, len) = (self.cur, self.pages.len());
                ui.label(RichText::new(format!("Page {}", n + 1)).weak());
                if ui.button("Rotate right").clicked() { self.edit(|d| edit::rotate(d, n, 90)); }
                if ui.button("Rotate left").clicked() { self.edit(|d| edit::rotate(d, n, -90)); }
                if ui.add_enabled(n > 0, egui::Button::new("Move up")).clicked() {
                    self.edit(|d| edit::move_page(d, n, n - 1));
                    self.goto = Some(n - 1);
                }
                if ui.add_enabled(n + 1 < len, egui::Button::new("Move down")).clicked() {
                    self.edit(|d| edit::move_page(d, n, n + 1));
                    self.goto = Some(n + 1);
                }
                if ui.add_enabled(len > 1, egui::Button::new("Delete")).clicked() { self.edit(|d| edit::delete(d, n)); }
                ui.separator();
                if ui.button("Insert PDF after…").clicked() {
                    if let Some(p) = dialog().pick_file() {
                        match std::fs::read(p) {
                            Ok(b) => self.edit(|d| edit::insert(d, n, &b).map(|_| ())),
                            Err(e) => self.msg = e.to_string(),
                        }
                    }
                }
            });
            if ui.button("Print").on_hover_text("Ctrl+P").clicked() { self.commit_text(); if !self.marked() { self.open_print(); } }
            if ui.button("OCR").on_hover_text("Make scanned pages searchable").clicked() { self.commit_text(); self.open_ocr(); }
            if ui.button("Convert").on_hover_text("To Word, text, pictures, or a PDF of chosen pages").clicked() { self.commit_text(); if !self.marked() { self.open_convert(); } }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.selectable_label(self.night, "Night").clicked() {
                    self.night = !self.night;
                    ui.ctx().set_theme(if self.night { egui::ThemePreference::Dark } else { egui::ThemePreference::System });
                }
                if ui.selectable_label(self.sidebar, "Pages").clicked() { self.sidebar = !self.sidebar; }
                if ui.selectable_label(self.find_open, "Find").clicked() { self.find_open = !self.find_open; }
                if ui.selectable_label(self.fit, "Fit").clicked() { self.fit = true; }
                if ui.button("+").clicked() { self.set_zoom(self.zoom * 1.2); }
                ui.label(format!("{:.0}%", self.zoom * 100.0));
                if ui.button("-").clicked() { self.set_zoom(self.zoom / 1.2); }
            });
        });
    }

    /// The marking tools, floating over the bottom of the page.
    fn tools(&mut self, ctx: &egui::Context) {
        let area = egui::Area::new(egui::Id::unique("tools")).anchor(egui::Align2::CENTER_BOTTOM, vec2(0.0, -42.0));
        area.show(ctx, |ui| {
            egui::Frame::popup(ui.style()).corner_radius(12).show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    for (t, n, k) in [(Tool::Select, "Select", "V"), (Tool::Edit, "Edit text", "E: click a line to change it, drag it to move it"), (Tool::Highlight, "Highlight", "H"), (Tool::Pen, "Pen", "P"), (Tool::Rect, "Box", "R"), (Tool::Text, "Text", "T"), (Tool::Cover, "Cover", "W: hides content visually, does not remove it"), (Tool::Redact, "Redact", "X: mark areas, then remove what is under them for good")] {
                        if ui.selectable_label(self.tool == t, n).on_hover_text(k).clicked() {
                            self.commit_text();
                            self.tool = t;
                        }
                    }
                    ui.separator();
                    if self.placing.is_some() {
                        if ui.button(RichText::new("Place here").color(ACCENT)).on_hover_text("Enter. Drag it to move, and drag the dot to resize").clicked() { self.commit_text(); }
                        if ui.button("Cancel").clicked() { self.placing = None; }
                    } else if self.signature.is_some() {
                        ui.menu_button("Sign", |ui| {
                            if ui.button("Place signature").clicked() { self.commit_text(); self.place(None); }
                            if ui.button("New signature…").clicked() { self.commit_text(); self.making = Some(Default::default()); }
                        });
                    } else if ui.button("Sign").on_hover_text("Draw a signature or use a picture of it").clicked() {
                        self.commit_text();
                        self.making = Some(Default::default());
                    }
                    if let Some(e) = &mut self.editing {
                        ui.separator();
                        let own = e.line.color;
                        for c in std::iter::once(own).chain([[0, 0, 0], [200, 30, 30], [20, 90, 200], [18, 130, 90]].into_iter().filter(|c| *c != own)) {
                            let (r, resp) = ui.allocate_exact_size(vec2(20.0, 20.0), Sense::click());
                            ui.painter().circle(r.center(), 6.5, Color32::from_rgb(c[0], c[1], c[2]), Stroke::new(1.0, Color32::GRAY));
                            if e.color == c { ui.painter().circle_stroke(r.center(), 8.5, Stroke::new(1.5, ACCENT)); }
                            if resp.clicked() { e.color = c; }
                        }
                        ui.add(egui::DragValue::new(&mut e.size).range(3.0..=200.0).speed(0.2).max_decimals(1).suffix(" pt"));
                        let remove = ui.button("Delete").on_hover_text("Remove this line").clicked();
                        let done = ui.button("Done").on_hover_text("Enter").clicked();
                        if remove { e.text.clear(); }
                        if remove || done { self.commit_text(); }
                    }
                    if !matches!(self.tool, Tool::Select | Tool::Cover | Tool::Edit | Tool::Redact) {
                        ui.separator();
                        for (i, c) in COLORS.iter().enumerate() {
                            let (r, resp) = ui.allocate_exact_size(vec2(20.0, 20.0), Sense::click());
                            ui.painter().circle_filled(r.center(), 6.5, Color32::from_rgb(c[0], c[1], c[2]));
                            if self.color == i { ui.painter().circle_stroke(r.center(), 8.5, Stroke::new(1.5, ACCENT)); }
                            if resp.clicked() { self.color = i; }
                        }
                    }
                    if self.tool == Tool::Redact {
                        ui.separator();
                        if self.redacting.is_some() {
                            ui.spinner();
                            ui.label("Removing…");
                        } else {
                            if self.find_open && !self.hits.is_empty() && ui.button(format!("Mark {} found", self.hits.len())).on_hover_text("Mark every search result").clicked() {
                                let new: Vec<_> = self.hits.iter().flat_map(|h| self.lines(h.0, h.1, h.2).into_iter().map(|r| (h.0, r))).collect();
                                for m in new { if !self.marks.contains(&m) { self.marks.push(m); } }
                            }
                            if self.marks.is_empty() {
                                ui.label(RichText::new("Drag over what should go").weak());
                            } else {
                                let red = egui::Button::new(RichText::new(format!("Remove {}", self.marks.len())).color(Color32::WHITE)).fill(Color32::from_rgb(190, 45, 40));
                                if ui.add(red).on_hover_text("Delete everything under the marks from the PDF").clicked() { self.redact(); }
                                if ui.button("Clear marks").clicked() { self.marks.clear(); }
                            }
                        }
                    }
                    if self.tool == Tool::Text { ui.add(egui::DragValue::new(&mut self.size).range(6.0..=96.0).suffix(" pt")); }
                    ui.separator();
                    if ui.add_enabled(!self.undo.is_empty(), egui::Button::new("Undo")).clicked() { self.step(true); }
                    if ui.add_enabled(!self.redo.is_empty(), egui::Button::new("Redo")).clicked() { self.step(false); }
                });
            });
        });
    }

    fn thumbs(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            for p in 0..self.pages.len() {
                let [w, h] = self.pages[p].0;
                let s = (104.0 / w).min(150.0 / h);
                let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), h * s + 24.0), Sense::click());
                if !ui.is_rect_visible(r) { continue; }
                let img = Rect::from_min_size(pos2(r.center().x - w * s / 2.0, r.top()), vec2(w, h) * s);
                ui.painter().rect_filled(img, 2.0, Color32::WHITE);
                if let Some(t) = self.texture(p, Kind::Thumb, s * 1.5) { picture(ui, t, img); }
                if p == self.cur { ui.painter().rect_stroke(img.expand(2.0), 3.0, Stroke::new(2.0, ACCENT), egui::StrokeKind::Outside); }
                ui.painter().text(pos2(r.center().x, img.bottom() + 5.0), egui::Align2::CENTER_TOP, p + 1, egui::FontId::proportional(11.0), ui.visuals().weak_text_color());
                if resp.clicked() { self.goto = Some(p); }
            }
        });
    }

    /// The bookmarks of the document as a list that folds.
    fn contents(&mut self, ui: &mut egui::Ui) {
        let mut shown = vec![];
        let mut hide = usize::MAX;
        for (i, m) in self.nav.marks.iter().enumerate() {
            if m.depth > hide { continue; }
            hide = if self.folded.contains(&i) { m.depth } else { usize::MAX };
            shown.push(i);
        }
        // The last bookmark at or before the current page.
        let page = |m: &links::Mark| if let Some(links::Target::Page(p, _)) = m.to { Some(p) } else { None };
        let here = shown.iter().filter(|i| page(&self.nav.marks[**i]).is_some_and(|p| p <= self.cur)).max_by_key(|i| (page(&self.nav.marks[**i]), std::cmp::Reverse(**i))).copied();
        let mut go = None;
        egui::ScrollArea::vertical().auto_shrink(false).show_rows(ui, 22.0, shown.len(), |ui, rows| {
            for &i in &shown[rows] {
                let m = &self.nav.marks[i];
                ui.allocate_ui_with_layout(vec2(ui.available_width(), 22.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    ui.set_min_height(22.0);
                    ui.spacing_mut().item_spacing.x = 0.0;
                    ui.add_space(m.depth.min(8) as f32 * 12.0);
                    let parent = self.nav.marks.get(i + 1).is_some_and(|n| n.depth > m.depth);
                    let (r, resp) = ui.allocate_exact_size(vec2(16.0, 22.0), if parent { Sense::click() } else { Sense::hover() });
                    if parent {
                        let folded = self.folded.contains(&i);
                        let (c, col) = (r.center(), ui.visuals().weak_text_color());
                        let tip = if folded { vec![c + vec2(-2.0, -4.0), c + vec2(3.0, 0.0), c + vec2(-2.0, 4.0)] } else { vec![c + vec2(-4.0, -2.0), c + vec2(0.0, 3.0), c + vec2(4.0, -2.0)] };
                        ui.painter().add(egui::Shape::line(tip, Stroke::new(1.5, col)));
                        if resp.clicked() && !self.folded.remove(&i) { self.folded.insert(i); }
                    }
                    let text = if here == Some(i) { RichText::new(&m.title).color(ACCENT).strong() } else { RichText::new(&m.title) };
                    let b = ui.add_enabled(m.to.is_some(), egui::Button::new(text).frame(false).truncate());
                    if b.on_hover_text(&m.title).clicked() { go = m.to.clone(); }
                });
            }
        });
        if let Some(t) = go { self.follow(t); }
    }

    fn canvas(&mut self, ui: &mut egui::Ui) {
        let avail = ui.available_size();
        let maxw = self.pages.iter().fold(1.0f32, |a, p| a.max(p.0[0]));
        if self.fit { self.zoom = ((avail.x - 48.0) / maxw).clamp(0.2, 2.5); }
        let dz = ui.input(|i| i.zoom_delta());
        if dz != 1.0 { self.set_zoom(self.zoom * dz); }
        let (z, gap) = (self.zoom, 14.0);
        self.view = avail.y / z;
        let total = self.pages.iter().map(|p| p.0[1] * z + gap).sum::<f32>() + gap + 60.0;
        let ppp = ui.ctx().pixels_per_point();
        egui::ScrollArea::both().auto_shrink(false).show(ui, |ui| {
            let (area, _) = ui.allocate_exact_size(vec2((maxw * z + 32.0).max(avail.x), total), Sense::hover());
            let clip = ui.clip_rect();
            let mut y = area.top() + gap;
            let mut best = (f32::MAX, 0);
            for p in 0..self.pages.len() {
                let size = Vec2::from(self.pages[p].0) * z;
                let r = Rect::from_min_size(pos2(area.center().x - size.x / 2.0, y), size);
                y += size.y + gap;
                if self.goto == Some(p) {
                    // The scroll area leaves its usual spacing above the spot.
                    let down = if self.goto_y == 0.0 { -gap } else { self.goto_y * z + ui.spacing().item_spacing.y };
                    ui.scroll_to_rect(Rect::from_min_size(r.min + vec2(0.0, down), vec2(1.0, clip.height())), Some(egui::Align::Min));
                    (self.goto, self.goto_y) = (None, 0.0);
                }
                let dist = (r.top() - clip.top() - clip.height() * 0.3).max(clip.top() + clip.height() * 0.3 - r.bottom()).max(0.0);
                if dist < best.0 { best = (dist, p); self.top = (clip.top() - r.top()) / z; }
                if !r.intersects(clip) {
                    if r.bottom() < clip.top() - 3000.0 || r.top() > clip.bottom() + 3000.0 { self.tex.remove(&(p, Kind::Page)); }
                    continue;
                }
                self.page(ui, p, r, z, ppp);
            }
            self.cur = best.1;
        });
    }

    fn page(&mut self, ui: &mut egui::Ui, p: usize, r: Rect, z: f32, ppp: f32) {
        let paper = if self.night { Color32::from_gray(30) } else { Color32::WHITE };
        ui.painter().rect_filled(r, 2.0, paper);
        // Cap bitmap size so a huge page cannot exhaust memory.
        let longest = r.width().max(r.height()) * ppp;
        let scale = z * ppp * (6000.0 / longest).min(1.0);
        if let Some(t) = self.texture(p, Kind::Page, scale) { picture(ui, t, r); }
        if !self.text.contains_key(&p) { self.request(p, Kind::Text, 1.0); }
        let to = |q: [f32; 4]| Rect::from_min_max(r.min + vec2(q[0], q[1]) * z, r.min + vec2(q[2], q[3]) * z);
        let paint = ui.painter().with_clip_rect(ui.clip_rect().intersect(r));
        if self.find_open {
            for (i, h) in self.hits.iter().enumerate().filter(|h| h.1.0 == p) {
                let a = if i == self.hit { 130 } else { 60 };
                for q in self.lines(p, h.1, h.2) { paint.rect_filled(to(q), 2.0, Color32::from_rgba_unmultiplied(255, 150, 0, a)); }
            }
        }
        if let Some((_, a, b)) = self.sel.filter(|s| s.0 == p) {
            for q in self.lines(p, a, b) { paint.rect_filled(to(q), 1.0, Color32::from_rgba_unmultiplied(18, 156, 116, 70)); }
        }
        let resp = ui.interact(r, ui.scope_id().with(("page", p)), Sense::click_and_drag());
        if resp.hovered() {
            ui.ctx().set_cursor_icon(if matches!(self.tool, Tool::Select | Tool::Highlight | Tool::Text | Tool::Edit) { egui::CursorIcon::Text } else { egui::CursorIcon::Crosshair });
        }
        let at = |q: Pos2| { let v = (q - r.min) / z; [v.x, v.y] };
        self.show_fields(ui, p, r, z);
        let mut field = None;
        if self.tool == Tool::Select && !resp.dragged()
            && let Some(q) = resp.hover_pos().or(resp.interact_pointer_pos())
            && let Some(f) = self.field_at(p, at(q)) {
            ui.ctx().set_cursor_icon(if matches!(f.kind, forms::Kind::Text { .. }) { egui::CursorIcon::Text } else { egui::CursorIcon::PointingHand });
            field = Some(f.clone());
        }
        let resp = match &field { Some(f) if !f.name.is_empty() && self.filling.is_none() => resp.on_hover_text_at_pointer(&f.name), _ => resp };
        let mut link = None;
        if self.tool == Tool::Select && !resp.dragged()
            && let Some(q) = resp.hover_pos().or(resp.interact_pointer_pos())
            && let Some(l) = self.link_at(p, at(q)) {
            paint.rect_filled(to(links::on_screen(l.r, self.pages[p].1)), 2.0, ACCENT.gamma_multiply(0.18));
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            link = Some(l.to.clone());
        }
        let resp = match &link { Some(l) => resp.on_hover_text_at_pointer(l.about()), None => resp };
        let c = COLORS[self.color];
        let col = Color32::from_rgb(c[0], c[1], c[2]);
        if resp.clicked() {
            self.sel = None;
            if let Some(l) = link { self.follow(l); }
            let had = self.typing.is_some() || self.editing.is_some();
            // Clicking the field again while its list is open closes the list.
            let same = matches!((&self.filling, &field), (Some(a), Some(b)) if a.field.id == b.id);
            self.commit_text();
            if let Some(f) = field.filter(|_| !same) { self.use_field(p, f); }
            if self.tool == Tool::Text && !had {
                if let Some(q) = resp.interact_pointer_pos() { self.typing = Some((p, at(q), String::new())); }
            }
        }
        let red = Color32::from_rgb(200, 45, 40);
        for m in self.marks.iter().filter(|m| m.0 == p) {
            paint.rect(to(m.1), 0.0, red.gamma_multiply(0.25), Stroke::new(1.5, red), egui::StrokeKind::Inside);
        }
        if resp.clicked() && self.tool == Tool::Redact && self.redacting.is_none()
            && let Some([x, y]) = resp.interact_pointer_pos().map(at)
            && let Some(i) = self.marks.iter().rposition(|m| m.0 == p && x >= m.1[0] && x <= m.1[2] && y >= m.1[1] && y <= m.1[3]) { self.marks.remove(i); }
        if resp.clicked() && self.tool == Tool::Edit
            && let Some(q) = resp.interact_pointer_pos() { self.start_edit(p, at(q)); }
        if self.tool == Tool::Edit && self.editing.is_none() && !resp.dragged()
            && let Some(q) = resp.hover_pos()
            && let Some(l) = self.line_at(p, at(q)) { paint.rect_stroke(to(l.r).expand(2.0), 2.0, Stroke::new(1.0, ACCENT), egui::StrokeKind::Outside); }
        if resp.drag_started() {
            let q = ui.input(|i| i.pointer.press_origin()).or(resp.interact_pointer_pos());
            if let Some(q) = q { (self.drag, self.drag_page) = (vec![at(q)], p); }
        }
        if resp.dragged() && self.drag_page == p && !self.drag.is_empty() {
            if let Some(q) = resp.interact_pointer_pos() {
                let q = at(q);
                if self.drag.last() != Some(&q) { self.drag.push(q); }
            }
            let (a, b) = (self.drag[0], *self.drag.last().unwrap());
            let q = norm(a, b);
            match self.tool {
                Tool::Select | Tool::Highlight => {
                    if let (Some(a), Some(b)) = (self.nearest(p, a), self.nearest(p, b)) { self.sel = Some((p, a, b)); }
                }
                Tool::Pen => {
                    let pts = self.drag.iter().map(|q| r.min + vec2(q[0], q[1]) * z).collect();
                    paint.add(egui::Shape::line(pts, Stroke::new(2.0 * z, col)));
                }
                Tool::Rect => { paint.rect_stroke(to(q), 0.0, Stroke::new(1.5 * z, col), egui::StrokeKind::Middle); }
                Tool::Cover => { paint.rect_filled(to(q), 0.0, Color32::from_gray(235)); }
                Tool::Redact => { paint.rect(to(q), 0.0, red.gamma_multiply(0.25), Stroke::new(1.5, red), egui::StrokeKind::Inside); }
                Tool::Text => {}
                Tool::Edit => {
                    if self.editing.is_none() && let Some(l) = self.line_at(p, a) {
                        let r = to(l.r).translate(vec2(b[0] - a[0], b[1] - a[1]) * z);
                        paint.rect(r, 2.0, ACCENT.gamma_multiply(0.15), Stroke::new(1.0, ACCENT), egui::StrokeKind::Outside);
                    }
                }
            }
        }
        if resp.drag_stopped() && self.drag_page == p && self.drag.len() > 1 {
            let d = std::mem::take(&mut self.drag);
            let q = norm(d[0], d[d.len() - 1]);
            match self.tool {
                Tool::Highlight => {
                    let ls = self.sel.map(|s| self.lines(p, s.1, s.2)).unwrap_or_default();
                    self.apply(p, Mark::Highlight(if ls.is_empty() { vec![q] } else { ls }));
                }
                Tool::Pen => self.apply(p, Mark::Pen(d, 2.0)),
                Tool::Rect => self.apply(p, Mark::Rect(q, 1.5)),
                Tool::Cover => self.apply(p, Mark::Cover(q)),
                Tool::Redact if self.redacting.is_none() => {
                    let [w, h] = self.pages[p].0;
                    let q = [q[0].max(0.0), q[1].max(0.0), q[2].min(w), q[3].min(h)];
                    if q[2] - q[0] > 2.0 && q[3] - q[1] > 2.0 { self.marks.push((p, q)); }
                }
                Tool::Edit if self.editing.is_none() => {
                    let (a, b) = (d[0], d[d.len() - 1]);
                    if let Some(l) = self.line_at(p, a) {
                        let e = Editing { page: p, text: l.text.clone(), size: l.size, color: l.color, line: l, focus: false };
                        self.change_line(e, [b[0] - a[0], b[1] - a[1]]);
                    }
                }
                _ => {}
            }
        }
        self.show_signature(ui, p, r, z);
        let mut done = false;
        if let Some(e) = self.editing.as_mut().filter(|e| e.page == p) {
            let old = to(e.line.r);
            paint.rect_filled(old.expand(1.0), 0.0, paper);
            let c = if self.night { Color32::WHITE } else { Color32::from_rgb(e.color[0], e.color[1], e.color[2]) };
            let te = egui::TextEdit::singleline(&mut e.text).font(egui::FontId::proportional(e.size * z)).text_color(c).frame(egui::Frame::NONE);
            let area = Rect::from_min_size(old.min, vec2((r.right() - old.left()).max(old.width() + 80.0), old.height().max(e.size * z * 1.25)));
            let resp = ui.put(area, te);
            paint.line_segment([area.left_bottom(), area.right_bottom()], Stroke::new(1.0, ACCENT));
            if std::mem::take(&mut e.focus) { resp.request_focus(); }
            done = resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
        }
        if done { self.commit_text(); }
        if let Some((tp, o, s)) = &mut self.typing {
            if *tp == p {
                let pos = r.min + vec2(o[0], o[1]) * z;
                let te = egui::TextEdit::multiline(s).font(egui::FontId::proportional(self.size * z)).text_color(col).desired_rows(1).frame(egui::Frame::NONE).hint_text("Type, then click away");
                let id = ui.put(Rect::from_min_size(pos, vec2((r.right() - pos.x).max(60.0), self.size * z * 1.3)), te);
                if s.is_empty() { id.request_focus(); }
            }
        }
    }
}

fn norm(a: [f32; 2], b: [f32; 2]) -> [f32; 4] {
    [a[0].min(b[0]), a[1].min(b[1]), a[0].max(b[0]), a[1].max(b[1])]
}

fn picture(ui: &egui::Ui, t: egui::TextureId, r: Rect) {
    ui.painter().image(t, r, Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0)), Color32::WHITE);
}

fn dialog() -> rfd::FileDialog {
    rfd::FileDialog::new().add_filter("PDF", &["pdf"])
}

/// Quiet colors, with the green of the icon as the only accent.
fn theme(ctx: &egui::Context) {
    for t in [egui::Theme::Light, egui::Theme::Dark] {
        ctx.style_mut_of(t, |s| {
            let dark = t == egui::Theme::Dark;
            let v = &mut s.visuals;
            v.selection.bg_fill = if dark { Color32::from_rgb(20, 92, 72) } else { Color32::from_rgb(200, 240, 224) };
            v.selection.stroke.color = if dark { Color32::from_rgb(170, 240, 214) } else { Color32::from_rgb(8, 84, 62) };
            v.panel_fill = if dark { Color32::from_gray(26) } else { Color32::from_gray(252) };
            v.widgets.noninteractive.bg_stroke.color = if dark { Color32::from_gray(44) } else { Color32::from_gray(230) };
            v.widgets.inactive.weak_bg_fill = Color32::TRANSPARENT;
            s.spacing.button_padding = vec2(9.0, 5.0);
        });
    }
}

impl eframe::App for Folio {
    fn ui(&mut self, ui: &mut egui::Ui, _: &mut eframe::Frame) {
        self.draw(ui);
    }
}

impl Folio {
    fn draw(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        self.receive(&ctx);
        self.keys(&ctx);
        if let Some(p) = ctx.input(|i| (!i.raw.dropped_files.is_empty()).then(|| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).collect::<Vec<_>>())) { self.request_open(p); }
        if ctx.input(|i| i.viewport().close_requested()) { self.commit_text(); }
        if ctx.input(|i| i.viewport().close_requested()) && self.work.as_ref().is_some_and(|w| w.can_cancel()) {
            // Closing now would cut off a print or conversion halfway.
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
        } else if ctx.input(|i| i.viewport().close_requested()) && self.dirty && !self.closing {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.next = Some(Next::Close);
        }
        egui::Panel::top("bar").exact_size(42.0).show(ui, |ui| self.toolbar(ui));
        if self.find_open {
            egui::Panel::top("find").exact_size(36.0).show(ui, |ui| {
                ui.horizontal_centered(|ui| {
                    let r = ui.add(egui::TextEdit::singleline(&mut self.find).hint_text("Find in document").desired_width(240.0));
                    if self.find.is_empty() { r.request_focus(); }
                    if r.changed() {
                        self.hit = 0;
                        for p in 0..self.pages.len() {
                            if !self.text.contains_key(&p) { self.request(p, Kind::Text, 1.0); }
                        }
                        self.search();
                        self.jump(0);
                    }
                    let enter = r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                    if enter { r.request_focus(); }
                    if ui.button("Previous").clicked() { self.jump(-1); }
                    if ui.button("Next").clicked() || enter { self.jump(1); }
                    if !self.find.is_empty() {
                        ui.label(if self.hits.is_empty() { "No matches".into() } else { format!("{} of {}", self.hit + 1, self.hits.len()) });
                    }
                });
            });
        }
        egui::Panel::bottom("status").exact_size(26.0).show(ui, |ui| {
            ui.horizontal_centered(|ui| {
                if !self.pages.is_empty() {
                    let r = ui.add(egui::TextEdit::singleline(&mut self.goto_text).hint_text((self.cur + 1).to_string()).desired_width(34.0));
                    if r.lost_focus() {
                        if let Ok(n) = self.goto_text.trim().parse::<usize>() { self.goto = Some(n.clamp(1, self.pages.len()) - 1); }
                        self.goto_text.clear();
                    }
                    ui.label(format!("of {}", self.pages.len()));
                    let n = self.path.as_ref().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    ui.label(RichText::new(format!("{n}{}", if self.dirty { " (edited)" } else { "" })).weak());
                }
                if !self.back.is_empty() && ui.button("Back").on_hover_text("Alt+Left: return to where you were").clicked() { self.go_back(); }
                ui.label(&self.msg);
            });
        });
        if self.sidebar && !self.pages.is_empty() {
            let both = !self.nav.marks.is_empty();
            let list = both && self.contents;
            egui::Panel::left(if list { "contents" } else { "pages" }).exact_size(if list { 260.0 } else { 140.0 }).resizable(false).show(ui, |ui| {
                if both {
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 2.0;
                        ui.spacing_mut().button_padding.x = 6.0;
                        if ui.selectable_label(!list, "Thumbs").clicked() { self.contents = false; }
                        if ui.selectable_label(list, "Contents").clicked() { self.contents = true; }
                    });
                    ui.add_space(4.0);
                }
                if list { self.contents(ui) } else { self.thumbs(ui) }
            });
        }
        let desk = if ui.visuals().dark_mode { Color32::from_gray(16) } else { Color32::from_gray(238) };
        egui::CentralPanel::no_frame().frame(egui::Frame::NONE.fill(desk)).show(ui, |ui| {
            if self.pages.is_empty() {
                ui.centered_and_justified(|ui| ui.label(RichText::new("Drop a PDF, picture or Word file here, or press Ctrl+O").size(18.0).weak()));
            } else {
                self.canvas(ui);
            }
        });
        if !self.pages.is_empty() { self.tools(&ctx); }
        self.dialogs(&ctx);
        self.signature_window(&ctx);
        self.update_window(&ctx);
        let closing = ctx.input(|i| i.viewport().close_requested());
        self.keep_place(ctx.input(|i| i.time), closing);
        // The file name first, so windows can be told apart in the taskbar.
        let name = self.path.as_ref().and_then(|p| p.file_name()).map(|n| format!("{}{} - Folio", if self.dirty { "*" } else { "" }, n.to_string_lossy()));
        let name = name.unwrap_or("Folio".into());
        if name != self.title {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(name.clone()));
            self.title = name;
        }
        if self.next.is_some() {
            egui::Modal::new(egui::Id::unique("unsaved")).frame(dialogs::card(&ctx)).show(&ctx, |ui| {
                ui.heading("Save your changes?");
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    let save = ui.button("Save").clicked();
                    let drop = ui.button("Don't save").clicked();
                    if ui.button("Cancel").clicked() { self.next = None; }
                    if drop || (save && self.save(false)) {
                        match self.next.take() {
                            Some(Next::Open(p)) => self.open_any(p),
                            Some(Next::Close) => {
                                self.closing = true;
                                ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                            }
                            None => {}
                        }
                    }
                });
            });
        }
    }
}

fn main() -> eframe::Result {
    if std::env::args_os().nth(1).is_some_and(|a| a == "--uninstall") {
        uninstall::run(std::env::args_os().nth(2).is_some_and(|a| a == "--quiet"));
        return Ok(());
    }
    if let Ok(exe) = std::env::current_exe() { update::tidy(&exe); }
    let icon = egui::IconData { rgba: include_bytes!("../assets/folio.rgba").to_vec(), width: 64, height: 64 };
    let opt = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_icon(icon).with_inner_size([1180.0, 820.0]).with_min_inner_size([760.0, 420.0]).with_drag_and_drop(true),
        ..Default::default()
    };
    eframe::run_native("Folio", opt, Box::new(|cc| Ok(Box::new(Folio::new(&cc.egui_ctx, std::env::args_os().nth(1).map(PathBuf::from))))))
}

#[cfg(test)]
mod tests;
