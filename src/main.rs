#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
//! Folio: a small, fast PDF viewer and editor.
mod certify;
mod compare;
mod convert;
mod dialogs;
mod docx;
mod edit;
mod engine;
mod fonts;
mod forms;
mod icons;
mod layout;
mod links;
mod notes;
mod outline;
mod ocr;
mod pick;
mod print;
mod protect;
mod redact;
mod retype;
mod running;
mod sign;
mod store;
mod tabs;
mod ui;
mod uninstall;
mod update;
mod word;

use eframe::egui::{self, Color32, Key, Modifiers, Pos2, Rect, RichText, Sense, Stroke, Vec2, pos2, vec2};
use edit::Mark;
use engine::{Ch, Data, Job, Kind, Out, Queue};
use hayro::kurbo::Affine;
use lopdf::Permissions;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};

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
    Underline,
    Strike,
    Note,
    Stamp,
    Distance,
    Area,
}

/// Typed text of Folio that is being changed: its place in the list, its old area, and what it was.
struct Retyping {
    at: usize,
    r: [f32; 4],
    was: (String, f32, usize),
    focus: bool,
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

/// Where a page is on the screen, and how it is turned for reading.
#[derive(Clone, Copy)]
struct Spot {
    r: Rect,
    z: f32,
    /// Quarter turns to the right.
    turn: u8,
    size: [f32; 2],
}

impl Spot {
    /// From page points to the screen.
    fn pos(&self, q: [f32; 2]) -> Pos2 {
        let [w, h] = self.size;
        let v = match self.turn {
            0 => q,
            1 => [h - q[1], q[0]],
            2 => [w - q[0], h - q[1]],
            _ => [q[1], w - q[0]],
        };
        self.r.min + Vec2::from(v) * self.z
    }

    fn rect(&self, q: [f32; 4]) -> Rect {
        Rect::from_two_pos(self.pos([q[0], q[1]]), self.pos([q[2], q[3]]))
    }

    /// From the screen to page points.
    fn at(&self, p: Pos2) -> [f32; 2] {
        let ([w, h], v) = (self.size, (p - self.r.min) / self.z);
        match self.turn {
            0 => [v.x, v.y],
            1 => [v.y, h - v.x],
            2 => [w - v.x, h - v.y],
            _ => [w - v.y, v.x],
        }
    }

    fn picture(&self, ui: &egui::Ui, t: egui::TextureId) {
        let [w, h] = self.size;
        let mut m = egui::Mesh::with_texture(t);
        for (q, uv) in [([0.0, 0.0], pos2(0.0, 0.0)), ([w, 0.0], pos2(1.0, 0.0)), ([w, h], pos2(1.0, 1.0)), ([0.0, h], pos2(0.0, 1.0))] {
            m.vertices.push(egui::epaint::Vertex { pos: self.pos(q), uv, color: Color32::WHITE });
        }
        m.indices = vec![0, 1, 2, 0, 2, 3];
        ui.painter().add(m);
    }
}

/// One open document. The window around it is in `tabs`.
struct Folio {
    queue: Queue,
    /// For the threads that draw pages. They start with the first page.
    tx: Option<Sender<Out>>,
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
    /// Fit the whole page, not only its width.
    whole: bool,
    /// Quarter turns of each page while reading. Never written to the file.
    turns: Vec<u8>,
    night: bool,
    sidebar: bool,
    cur: usize,
    goto: Option<usize>,
    /// How far down the page to go, in page points.
    goto_y: f32,
    /// How far the arrow keys move the pages, in points on the screen.
    push: Vec2,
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
    /// The PDFs read last, for the start page. Read when it is first shown.
    recent: Option<Vec<PathBuf>>,
    recent_rx: Option<Receiver<Vec<PathBuf>>>,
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
    /// The colors last used for highlighting, for text, and for everything else.
    colors: [usize; 3],
    /// The chosen annotation: its page, and its place in the page's list.
    chosen: Option<(usize, usize)>,
    /// Where the pointer took hold of it, and whether to resize it.
    moving: Option<(Pos2, bool)>,
    noting: Option<notes::Noting>,
    /// The chosen bookmark, and a name being typed for one.
    bookmark: Option<usize>,
    naming: Option<outline::Naming>,
    /// How the open file is protected, and the question for a password.
    lock: Option<protect::Lock>,
    asking: Option<protect::Asking>,
    compared: Option<compare::Compared>,
    /// Take from the file which bookmarks are folded.
    refold: bool,
    retyping: Option<Retyping>,
    stamp: notes::Stamp,
    measure: notes::Measure,
    /// The corners clicked so far while measuring an area.
    outline: Option<(usize, Vec<[f32; 2]>)>,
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
    /// The search is new, so the first match is shown as soon as it is known.
    fresh: bool,
    /// The find box is to take the keyboard.
    find_focus: bool,
    /// Whether the tools and the list beside the page were open in the last frame.
    sides: [bool; 2],
    /// The page the list of small pictures was last moved to.
    thumb_at: Option<usize>,
    msg: String,
    /// The message on screen, and since when.
    said: (String, f64),
    panel: ui::Panel,
    panel_open: bool,
    /// What the window should do, such as opening a file in another tab.
    orders: Vec<tabs::Order>,
    /// The name of the file is already on a tab.
    tabbed: bool,
    /// The window asks something, so keys are not for the document.
    paused: bool,
    pick: pick::Pick,
    dialog: Option<dialogs::Dialog>,
    work: Option<dialogs::Work>,
    ctx: egui::Context,
}

impl Folio {
    fn new(ctx: &egui::Context) -> Self {
        let (tx, rx) = channel();
        Self {
            queue: Default::default(),
            tx: Some(tx),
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
            whole: false,
            turns: vec![],
            night: false,
            sidebar: false,
            cur: 0,
            goto: None,
            goto_y: 0.0,
            push: Vec2::ZERO,
            top: 0.0,
            back: vec![],
            nav: Default::default(),
            nav_rx: None,
            nav_ver: 0,
            contents: false,
            title: "Folio".into(),
            remember: store::remembers(&store::folder()),
            kept: None,
            recent: None,
            recent_rx: None,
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
            colors: [0, 4, 3],
            chosen: None,
            moving: None,
            noting: None,
            bookmark: None,
            naming: None,
            lock: None,
            asking: None,
            compared: None,
            refold: false,
            retyping: None,
            stamp: notes::Stamp { word: notes::STAMPS[0].into(), date: true },
            measure: notes::Measure { scale: 1.0, unit: notes::UNITS[0] },
            outline: None,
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
            fresh: false,
            find_focus: false,
            sides: [false; 2],
            thumb_at: None,
            hit: 0,
            msg: String::new(),
            said: Default::default(),
            panel: ui::Panel::All,
            panel_open: true,
            orders: vec![],
            tabbed: false,
            paused: false,
            pick: Default::default(),
            dialog: None,
            work: None,
            ctx: ctx.clone(),
        }
    }

    /// Open another window. Every window is a separate program, so one cannot disturb another.
    fn window(&mut self, f: Option<&Path>) {
        #[cfg(test)]
        self.msg.push_str(&format!("[window {}]", f.map_or("empty".into(), |f| f.file_name().unwrap().to_string_lossy().into_owned())));
        #[cfg(not(test))]
        if let Err(e) = std::env::current_exe().and_then(|exe| std::process::Command::new(exe).arg("--window").args(f).spawn()) {
            self.msg = format!("Could not open another window: {e}");
        }
    }

    fn ask_windows(&mut self) {
        if let Some(f) = rfd::FileDialog::new().add_filter("PDF", &["pdf"]).pick_files() {
            for f in f.iter().take(20) { self.window(Some(f)); }
        }
    }

    /// Write down where this PDF is being read. Not on every move, as the file is on disk.
    fn keep_place(&mut self, now: f64, at_once: bool) {
        let Some(p) = self.path.clone().filter(|_| self.remember && self.goto.is_none() && !self.pages.is_empty()) else { return };
        // The turn is not kept, so a turned page is reopened at its top.
        let top = if self.turns[self.cur] == 0 { self.top.max(0.0).round() } else { 0.0 };
        let at = store::Place { page: self.cur, top, zoom: (!self.fit).then_some(self.zoom) };
        if self.kept == Some(at) { return; }
        if !at_once && now - self.kept_at < 2.0 {
            self.ctx.request_repaint_after(std::time::Duration::from_secs(2));
            return;
        }
        // Another window may have turned remembering off.
        self.remember = store::remembers(&store::folder());
        if self.remember { store::keep(&store::folder(), &p, at); }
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
        match std::fs::read(p) {
            Ok(b) => self.unlock(p, Arc::new(b), None),
            Err(e) => self.msg = format!("Could not open the file: {e}"),
        }
    }

    fn opened(&mut self, p: &Path, b: Bytes, lock: Option<protect::Lock>) {
        self.keep_place(0.0, true);
        if self.show(b) {
            (self.lock, self.compared) = (lock, None);
            self.path = Some(p.to_owned());
            (self.undo, self.redo, self.dirty) = (vec![], vec![], false);
            (self.cur, self.goto, self.msg) = (0, Some(0), String::new());
            (self.fit, self.whole, self.kept) = (true, false, None);
            self.turns.fill(0);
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

    /// Display a new version of the document.
    fn show(&mut self, b: Bytes) -> bool {
        match engine::page_info(&b) {
            Ok(p) if !p.is_empty() => {
                self.pages = p;
                if self.turns.len() != self.pages.len() {
                    // Pages came or went. Keep the turn only if all pages share it.
                    let t = self.turns.first().copied().filter(|t| self.turns.iter().all(|u| u == t)).unwrap_or(0);
                    self.turns = vec![t; self.pages.len()];
                }
                self.ver += 1;
                self.bytes = Some(b.clone());
                // Reading a large file takes a moment, so it happens beside the window.
                let (tx, rx) = channel();
                let (ver, bytes, ctx) = (self.ver, b.clone(), self.ctx.clone());
                std::thread::spawn(move || {
                    let nav = std::panic::catch_unwind(|| links::read(&bytes)).unwrap_or_else(|_| links::Nav { failed: true, ..Default::default() });
                    let _ = tx.send((ver, nav));
                    ctx.request_repaint();
                });
                self.nav_rx = Some(rx);
                self.pending.clear();
                self.text.clear();
                (self.sel, self.typing, self.editing, self.parsed) = (None, None, None, None);
                (self.filling, self.placing) = (None, None);
                (self.chosen, self.moving, self.noting, self.retyping, self.outline) = (None, None, None, None, None);
                (self.bookmark, self.naming) = (None, None);
                self.marks.clear();
                self.editable.clear();
                self.drag.clear();
                self.hits.clear();
                self.fresh = false;
                let mut g = self.queue.0.lock().unwrap();
                (g.ver, g.bytes) = (self.ver, Some(b));
                g.jobs.clear();
                drop(g);
                self.queue.1.notify_all();
                // The words being searched for are looked up again in the whole document.
                if self.find_open && !self.find.is_empty() {
                    for p in 0..self.pages.len() { self.request(p, Kind::Text, 1.0); }
                }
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

    /// Change the content, which the owner of a protected PDF may not allow.
    fn edit(&mut self, f: impl FnOnce(&mut lopdf::Document) -> edit::Res<()>) {
        if self.may(Permissions::MODIFIABLE, "changes") { self.change(f); }
    }

    /// Add or change comments.
    fn comment(&mut self, f: impl FnOnce(&mut lopdf::Document) -> edit::Res<()>) {
        if self.may(Permissions::ANNOTABLE, "comments") { self.change(f); }
    }

    /// Add, remove or turn pages, or change the bookmarks.
    fn arrange(&mut self, f: impl FnOnce(&mut lopdf::Document) -> edit::Res<()>) {
        if self.may(Permissions::MODIFIABLE | Permissions::ASSEMBLABLE, "changes") { self.change(f); }
    }

    fn change(&mut self, f: impl FnOnce(&mut lopdf::Document) -> edit::Res<()>) {
        let Some(old) = self.bytes.clone() else { return };
        let shown = self.pages.len();
        let new = edit::load(&old).and_then(|mut d| {
            if edit::pages(&d).len() != shown {
                return Err(DAMAGED.into());
            }
            f(&mut d).and_then(|_| edit::save(&mut d))
        });
        self.accept(old, new);
    }

    /// A change must reach the page it was made on, which a damaged list of pages does not promise.
    fn sound(&mut self) -> bool {
        let odd = self.nav_ver == self.ver && self.nav.pages != 0 && self.nav.pages != self.pages.len();
        if odd { self.msg = DAMAGED.into(); }
        !odd
    }

    /// Marked areas still hold their content, so the file must not leave Folio like this.
    fn marked(&mut self) -> bool {
        let some = !self.marks.is_empty() || self.redacting.is_some();
        if some { self.msg = "Nothing has been removed yet. Press Remove or Clear marks in the Redact tool first.".into(); }
        some
    }

    fn redact(&mut self) {
        let Some(b) = self.bytes.clone().filter(|_| !self.marks.is_empty() && self.redacting.is_none()) else { return };
        if !self.may(Permissions::MODIFIABLE, "changes") || !self.sound() { return; }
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
        if rep.shared { self.msg += " A covered picture is also drawn elsewhere in the file, where it is whole."; }
        if rep.attachments { self.msg += " Attached files were not checked."; }
    }

    /// Show a changed document and remember the old one for undo.
    fn accept(&mut self, old: Bytes, new: edit::Res<Vec<u8>>) {
        match new {
            Ok(b) => {
                let signed = self.lock.is_none() && self.nav.signed.iter().any(|s| s.state == certify::State::Good);
                if self.show(Arc::new(b)) {
                    self.undo.push(old);
                    // Each step is a whole copy of the file, so a large file keeps fewer of them.
                    while self.undo.len() > 30 || (self.undo.len() > 3 && self.undo.iter().map(|b| b.len()).sum::<usize>() > 600 << 20) {
                        self.undo.remove(0);
                    }
                    self.redo.clear();
                    self.dirty = true;
                    self.msg.clear();
                    if signed {
                        self.nav.signed.clear();
                        self.msg = "This change makes the signature in this PDF invalid. Undo brings it back.".into();
                    }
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
        let Some(mut b) = self.bytes.clone() else { return false };
        let p = match (&self.path, ask) {
            (Some(p), false) if !self.redacted => Some(p.clone()),
            (Some(p), _) if self.redacted => {
                let n = p.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                dialog().set_file_name(format!("{n}-redacted.pdf")).save_file()
            }
            (Some(p), _) => {
                let d = dialog().set_file_name(p.file_name().unwrap_or_default().to_string_lossy());
                p.parent().map_or(d.clone(), |f| d.set_directory(f)).save_file()
            }
            _ => dialog().set_file_name("document.pdf").save_file(),
        };
        let Some(p) = p else { return false };
        if let Some(l) = &self.lock {
            match protect::seal(&b, l) {
                Ok(s) => b = Arc::new(s),
                Err(e) => { self.msg = e; return false; }
            }
        }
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
            if let Some(tx) = self.tx.take() {
                for _ in 0..3 {
                    let (q, t, c) = (self.queue.clone(), tx.clone(), self.ctx.clone());
                    std::thread::spawn(move || engine::worker(q, t, c));
                }
            }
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
            if std::mem::take(&mut self.refold) || self.nav.marks.len() != n.marks.len() {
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
                    self.found(o.job.page);
                }
                Data::Failed => self.msg = format!("Page {} could not be drawn.", o.job.page + 1),
            }
        }
    }

    /// Where the words being searched for are on one page.
    fn hits_on(&self, p: usize, q: &[char]) -> Vec<(usize, usize, usize)> {
        let Some(t) = self.text.get(&p).filter(|_| !q.is_empty()) else { return vec![] };
        let hay: Vec<(char, usize)> = t
            .iter()
            .enumerate()
            .flat_map(|(i, c)| c.s.to_lowercase().chars().map(move |c| (if c == '\n' { ' ' } else { c }, i)).collect::<Vec<_>>())
            .collect();
        hay.windows(q.len()).filter(|w| w.iter().zip(q).all(|(a, b)| a.0 == *b)).map(|w| (p, w[0].1, w[q.len() - 1].1)).collect()
    }

    fn search(&mut self) {
        let q: Vec<char> = self.find.to_lowercase().chars().collect();
        self.hits = (0..self.pages.len()).flat_map(|p| self.hits_on(p, &q)).collect();
        self.hit = self.hit.min(self.hits.len().saturating_sub(1));
    }

    /// The text of a page has arrived: search it too, and stay at the match that was shown.
    fn found(&mut self, p: usize) {
        if self.find.is_empty() {
            return;
        }
        let q: Vec<char> = self.find.to_lowercase().chars().collect();
        let shown = self.hits.get(self.hit).copied();
        self.hits.retain(|h| h.0 != p);
        let at = self.hits.partition_point(|h| h.0 < p);
        self.hits.splice(at..at, self.hits_on(p, &q));
        if self.fresh && self.find_open {
            // Nobody has stepped through the matches yet, so the first one is the one to show.
            let first = self.hits.first().copied();
            if first.is_some() && (first != shown || self.hit != 0) {
                self.hit = 0;
                self.jump(0);
            }
        } else {
            self.hit = shown.and_then(|s| self.hits.iter().position(|h| *h == s)).unwrap_or(self.hit).min(self.hits.len().saturating_sub(1));
        }
    }

    fn jump(&mut self, by: isize) {
        if !self.hits.is_empty() {
            self.hit = (self.hit as isize + by).rem_euclid(self.hits.len() as isize) as usize;
            let (p, a, _) = self.hits[self.hit];
            // A match far down a large page comes into view, too.
            let y = self.text.get(&p).and_then(|t| t.get(a)).map_or(0.0, |c| c.r[1]);
            let whole = self.turns.get(p).is_some_and(|t| *t != 0) || self.size(p)[1] <= self.view;
            (self.goto, self.goto_y) = (Some(p), if whole { 0.0 } else { (y - self.view / 3.0).max(0.0) });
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
                let y = spot.map_or(0.0, |s| {
                    let q = self.pages[p].1 * hayro::kurbo::Point::new(s[0] as f64, s[1] as f64);
                    self.spot(p, Pos2::ZERO, 1.0).pos([q.x as f32, q.y as f32]).y
                });
                (self.goto, self.goto_y) = (Some(p), y.clamp(0.0, self.size(p)[1]));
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
        // The letters may be those of another page, or of the page before a change.
        for c in t.get(a.min(b)..=a.max(b).min(t.len().saturating_sub(1))).unwrap_or_default() {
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
        if let Some(p) = pick.pick_files() { self.request_open(p); }
    }

    fn request_open(&mut self, p: Vec<PathBuf>) {
        self.commit_text();
        self.orders.push(tabs::Order::Open(p));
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
            Some(line) => {
                self.straighten(p, line.r[1]);
                self.editing = Some(Editing { page: p, text: line.text.clone(), size: line.size, color: line.color, line, focus: true });
            }
            None if self.editable(p).is_empty() && self.msg.is_empty() => self.msg = "This page has no text that can be changed. A scan is a picture: use Cover and Text instead.".into(),
            None => {}
        }
    }

    fn change_line(&mut self, e: Editing, shift: [f32; 2]) {
        if !self.may(Permissions::MODIFIABLE, "changes") || !self.sound() { return; }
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
        self.commit_note();
        if let Some((p, at, s)) = self.typing.take() {
            if let Err(e) = edit::latin(&s) {
                // The text stays in its box, where it can be put right.
                (self.typing, self.msg) = (Some((p, at, s)), e);
                return;
            }
            let old = self.retyping.take();
            let (tf, c) = (self.pages[p].1, COLORS[self.colors[1]].map(|v| v as f32 / 255.0));
            let empty = s.trim().is_empty();
            if old.as_ref().is_some_and(|o| o.was == (s.clone(), self.size, self.colors[1])) || (old.is_none() && empty) { return; }
            let m = Mark::Text(at, s, self.size);
            self.comment(|d| {
                if !empty { edit::mark(d, p, tf, &m, c)?; }
                // The new text was added at the end, so the old one is still where it was.
                old.map_or(Ok(()), |o| notes::remove(d, p, o.at))
            });
        }
    }

    /// Which of the last used colors belongs to a tool.
    fn color_of(t: Tool) -> usize {
        match t { Tool::Highlight => 0, Tool::Text => 1, _ => 2 }
    }

    fn color(&self) -> usize {
        self.colors[Self::color_of(self.tool)]
    }

    fn set_color(&mut self, i: usize) {
        self.colors[Self::color_of(self.tool)] = i;
    }

    fn apply(&mut self, p: usize, m: Mark) {
        let (tf, c) = (self.pages[p].1, COLORS[self.color()].map(|v| v as f32 / 255.0));
        self.comment(|d| edit::mark(d, p, tf, &m, c));
    }

    fn keys(&mut self, ctx: &egui::Context) {
        if self.held() || self.paused { return; }
        let hit = |m, k| ctx.input_mut(|i| i.consume_key(m, k));
        let (c, cs) = (Modifiers::COMMAND, Modifiers::COMMAND | Modifiers::SHIFT);
        if hit(c, Key::N) { self.window(None); }
        if hit(cs, Key::S) { self.commit_text(); self.save(true); }
        if hit(c, Key::S) { self.commit_text(); self.save(false); }
        if hit(cs, Key::O) { self.ask_windows(); }
        if hit(c, Key::O) { self.ask_open(); }
        if self.bytes.is_none() { return; }
        if hit(c, Key::P) { self.ask_print(); }
        if hit(c, Key::B) { self.new_bookmark(); }
        if hit(c, Key::F) { (self.find_open, self.find_focus) = (true, true); }
        if self.find_open && !self.find.is_empty() {
            if hit(Modifiers::SHIFT, Key::F3) { self.fresh = false; self.jump(-1); }
            if hit(Modifiers::NONE, Key::F3) { self.fresh = false; self.jump(1); }
        }
        if hit(c, Key::Plus) || hit(c, Key::Equals) { self.set_zoom(self.zoom * 1.2); }
        if hit(c, Key::Minus) { self.set_zoom(self.zoom / 1.2); }
        if hit(c, Key::Num0) { self.fit_to(false); }
        if hit(Modifiers::NONE, Key::F11) {
            let full = ctx.input(|i| i.viewport().fullscreen.unwrap_or(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(!full));
        }
        if hit(cs, Key::R) { self.turn_view(false, 3); }
        if hit(c, Key::R) { self.turn_view(false, 1); }
        if hit(Modifiers::NONE, Key::Escape) {
            // The first Escape only leaves the line being changed.
            if self.editing.take().is_some() || self.filling.take().is_some() || self.placing.take().is_some() { return; }
            if self.naming.take().is_some() || self.noting.take().is_some() || self.outline.take().is_some() || self.chosen.take().is_some() { return; }
            self.retyping = None;
            (self.typing, self.sel, self.find_open, self.tool) = (None, None, false, Tool::Select);
        }
        if ctx.memory(|m| m.focused().is_some()) { return; }
        if hit(Modifiers::NONE, Key::Enter) {
            self.commit_signature();
            self.close_area();
        }
        if self.chosen_note().is_some_and(|n| !n.locked) && hit(Modifiers::NONE, Key::Delete) { self.delete_note(); }
        if hit(Modifiers::ALT, Key::ArrowLeft) { self.go_back(); }
        if hit(cs, Key::Z) || hit(c, Key::Y) { self.step(false); }
        if hit(c, Key::Z) { self.step(true); }
        if ctx.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::Copy))) {
            if let Some(s) = self.copied() && self.may(Permissions::COPYABLE, "copying") { ctx.copy_text(s); }
        }
        let last = self.pages.len().saturating_sub(1);
        // A page that fits the window is turned. A larger one moves by nearly a window, so nothing is skipped.
        let fits = self.size(self.cur)[1] * self.zoom + 28.0 <= self.view * self.zoom;
        // Shift and the space bar is asked for first, as the space bar alone would take it too.
        let up = hit(Modifiers::NONE, Key::PageUp) || hit(Modifiers::SHIFT, Key::Space);
        let down = hit(Modifiers::NONE, Key::PageDown) || hit(Modifiers::NONE, Key::Space);
        if down { if fits { self.goto = Some((self.cur + 1).min(last)) } else { self.push.y += self.view * self.zoom * 0.9 } }
        if up { if fits { self.goto = Some(self.cur.saturating_sub(1)) } else { self.push.y -= self.view * self.zoom * 0.9 } }
        for (k, by) in [(Key::ArrowDown, vec2(0.0, 1.0)), (Key::ArrowUp, vec2(0.0, -1.0)), (Key::ArrowRight, vec2(1.0, 0.0)), (Key::ArrowLeft, vec2(-1.0, 0.0))] {
            if hit(Modifiers::NONE, k) { self.push += by * 70.0; }
        }
        if hit(Modifiers::NONE, Key::Home) { self.goto = Some(0); }
        if hit(Modifiers::NONE, Key::End) { self.goto = Some(last); }
        for (k, t) in [(Key::V, Tool::Select), (Key::H, Tool::Highlight), (Key::P, Tool::Pen), (Key::R, Tool::Rect), (Key::T, Tool::Text), (Key::W, Tool::Cover), (Key::E, Tool::Edit), (Key::X, Tool::Redact), (Key::U, Tool::Underline), (Key::K, Tool::Strike), (Key::N, Tool::Note), (Key::S, Tool::Stamp), (Key::M, Tool::Distance), (Key::A, Tool::Area)] {
            if hit(Modifiers::NONE, k) { self.use_tool(t); }
        }
    }

    fn set_zoom(&mut self, z: f32) {
        self.zoom = z.clamp(0.2, 5.0);
        self.fit = false;
        // What was at the top of the window stays there.
        (self.goto, self.goto_y) = (Some(self.cur), self.top.max(0.0));
    }

    /// A page's size as it is shown, in page points.
    fn size(&self, p: usize) -> [f32; 2] {
        let [w, h] = self.pages[p].0;
        if self.turns[p] % 2 == 1 { [h, w] } else { [w, h] }
    }

    fn spot(&self, p: usize, min: Pos2, z: f32) -> Spot {
        Spot { r: Rect::from_min_size(min, Vec2::from(self.size(p)) * z), z, turn: self.turns[p], size: self.pages[p].0 }
    }

    /// Turn pages for reading. The document stays as it is.
    fn turn_view(&mut self, all: bool, by: u8) {
        if self.pages.is_empty() { return; }
        self.commit_text();
        let some = if all { 0..self.pages.len() } else { self.cur..self.cur + 1 };
        for t in &mut self.turns[some] { *t = (*t + by) % 4; }
        self.goto = Some(self.cur);
    }

    /// Typing and placing need the page as it is in the file.
    fn straighten(&mut self, p: usize, y: f32) {
        if self.turns[p] != 0 {
            self.turns[p] = 0;
            (self.goto, self.goto_y) = (Some(p), (y - self.view / 3.0).max(0.0));
            self.msg = "The page was turned back, so you can type on it.".into();
        }
    }

    /// Pictures that were asked for and are not on the screen any more need not be drawn.
    fn forget_jobs(&mut self, kind: Kind, seen: &[usize]) {
        let mut dropped = vec![];
        let mut g = self.queue.0.lock().unwrap();
        g.jobs.retain(|j| {
            let keep = j.kind != kind || seen.contains(&j.page);
            if !keep { dropped.push(j.page); }
            keep
        });
        drop(g);
        for p in dropped { self.pending.remove(&(p, kind)); }
    }

    fn thumbs(&mut self, ui: &mut egui::Ui) {
        // A dialog may show one of these pictures too.
        let free = self.dialog.is_none();
        let mut seen = vec![];
        egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            ui.add_space(4.0);
            let clip = ui.clip_rect();
            for p in 0..self.pages.len() {
                let [w, h] = self.size(p);
                let s = (104.0 / w).min(150.0 / h);
                let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), h * s + 24.0), Sense::click());
                // The list follows the page that is being read.
                if p == self.cur && self.thumb_at != Some(p) {
                    self.thumb_at = Some(p);
                    if !clip.contains_rect(r) { ui.scroll_to_rect(r, Some(egui::Align::Center)); }
                }
                if !ui.is_rect_visible(r) {
                    if free && (r.bottom() < clip.top() - 4000.0 || r.top() > clip.bottom() + 4000.0) { self.tex.remove(&(p, Kind::Thumb)); }
                    continue;
                }
                seen.push(p);
                let img = Rect::from_min_size(pos2(r.center().x - w * s / 2.0, r.top()), vec2(w, h) * s);
                ui.painter().rect_filled(img, 2.0, if self.night { Color32::from_gray(30) } else { Color32::WHITE });
                if let Some(t) = self.texture(p, Kind::Thumb, s * 1.5) { self.spot(p, img.min, s).picture(ui, t); }
                if p == self.cur { ui.painter().rect_stroke(img.expand(2.0), 3.0, Stroke::new(2.0, ACCENT), egui::StrokeKind::Outside); }
                ui.painter().text(pos2(r.center().x, img.bottom() + 5.0), egui::Align2::CENTER_TOP, p + 1, egui::FontId::proportional(11.0), ui.visuals().weak_text_color());
                if resp.clicked() { self.goto = Some(p); }
            }
        });
        if free { self.forget_jobs(Kind::Thumb, &seen); }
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
        let (mut go, mut change) = (None, None);
        let current = self.nav_ver == self.ver;
        egui::ScrollArea::vertical().auto_shrink(false).show_rows(ui, 22.0, shown.len(), |ui, rows| {
            for &i in &shown[rows] {
                let depth = self.nav.marks[i].depth;
                ui.allocate_ui_with_layout(vec2(ui.available_width(), 22.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    ui.set_min_height(22.0);
                    ui.spacing_mut().item_spacing.x = 0.0;
                    ui.add_space(depth.min(8) as f32 * 12.0);
                    let parent = self.nav.marks.get(i + 1).is_some_and(|n| n.depth > depth);
                    let (r, resp) = ui.allocate_exact_size(vec2(16.0, 22.0), if parent { Sense::click() } else { Sense::hover() });
                    if parent {
                        let folded = self.folded.contains(&i);
                        let (c, col) = (r.center(), ui.visuals().weak_text_color());
                        let tip = if folded { vec![c + vec2(-2.0, -4.0), c + vec2(3.0, 0.0), c + vec2(-2.0, 4.0)] } else { vec![c + vec2(-4.0, -2.0), c + vec2(0.0, 3.0), c + vec2(4.0, -2.0)] };
                        ui.painter().add(egui::Shape::line(tip, Stroke::new(1.5, col)));
                        if resp.clicked() && !self.folded.remove(&i) { self.folded.insert(i); }
                    }
                    if self.naming.as_ref().is_some_and(|n| n.at == Some(i)) {
                        self.name_field(ui);
                        return;
                    }
                    let m = &self.nav.marks[i];
                    let text = if here == Some(i) { RichText::new(&m.title).color(ACCENT).strong() } else { RichText::new(&m.title) };
                    let back = if self.bookmark == Some(i) { ui.visuals().widgets.hovered.weak_bg_fill } else { Color32::TRANSPARENT };
                    let b = ui.add(egui::Button::new(if m.to.is_some() { text } else { text.weak() }).fill(back).stroke(Stroke::NONE).truncate()).on_hover_text(&m.title);
                    if b.clicked() { (go, self.bookmark) = (m.to.clone(), Some(i)); }
                    if current { b.context_menu(|ui| if let Some(c) = self.bookmark_menu(ui, i) { change = Some((i, c)); }); }
                });
            }
        });
        if let Some(t) = go { self.follow(t); }
        if let Some((i, c)) = change { self.change_bookmark(i, c); }
    }

    fn canvas(&mut self, ui: &mut egui::Ui) {
        let avail = ui.available_size();
        let sizes: Vec<_> = (0..self.pages.len()).map(|p| self.size(p)).collect();
        let (maxw, maxh) = sizes.iter().fold((1.0f32, 1.0f32), |a, s| (a.0.max(s[0]), a.1.max(s[1])));
        if self.fit {
            // A whole page stands clear of the dock.
            let z = (avail.x - 36.0) / maxw;
            let z = if self.whole { z.min((avail.y - 70.0) / maxh) } else { z }.clamp(0.2, 2.5);
            // A panel opened or the window changed: stay at the same place in the document.
            if (z - self.zoom).abs() > 0.001 && self.goto.is_none() && !self.whole {
                (self.goto, self.goto_y) = (Some(self.cur), self.top.max(0.0));
            }
            self.zoom = z;
        }
        let dz = ui.input(|i| i.zoom_delta());
        if dz != 1.0 { self.set_zoom(self.zoom * dz); }
        let (z, gap) = (self.zoom, 14.0);
        self.view = avail.y / z;
        let total = sizes.iter().map(|s| s[1] * z + gap).sum::<f32>() + gap + 60.0;
        let ppp = ui.ctx().pixels_per_point();
        let push = std::mem::take(&mut self.push);
        if push.x != 0.0 && maxw * z + 32.0 <= avail.x {
            // The whole width is on the screen, so left and right turn to the next page.
            self.goto = Some(if push.x > 0.0 { (self.cur + 1).min(sizes.len().saturating_sub(1)) } else { self.cur.saturating_sub(1) });
        }
        // There is room for the bar beside the pages.
        ui.spacing_mut().scroll.floating_allocated_width = 0.0;
        egui::ScrollArea::both().auto_shrink(false).show(ui, |ui| {
            let (area, _) = ui.allocate_exact_size(vec2((maxw * z + 32.0).max(avail.x), total), Sense::hover());
            if push != Vec2::ZERO { ui.scroll_with_delta(-push); }
            let clip = ui.clip_rect();
            let mut y = area.top() + gap;
            let mut best = (f32::MAX, 0);
            let mut seen = vec![];
            for p in 0..self.pages.len() {
                let size = Vec2::from(sizes[p]) * z;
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
                icons::note(ui, &format!("page {}", p + 1), r);
                seen.push(p);
                self.page(ui, p, self.spot(p, r.min, z), ppp);
            }
            self.forget_jobs(Kind::Page, &seen);
            self.cur = best.1;
        });
    }

    fn page(&mut self, ui: &mut egui::Ui, p: usize, spot: Spot, ppp: f32) {
        let (r, z) = (spot.r, spot.z);
        let paper = if self.night { Color32::from_gray(30) } else { Color32::WHITE };
        ui.painter().rect_filled(r, 2.0, paper);
        // Cap bitmap size so a huge page cannot exhaust memory.
        let longest = r.width().max(r.height()) * ppp;
        let scale = z * ppp * (6000.0 / longest).min(1.0);
        if let Some(t) = self.texture(p, Kind::Page, scale) { spot.picture(ui, t); }
        if !self.text.contains_key(&p) { self.request(p, Kind::Text, 1.0); }
        let to = |q: [f32; 4]| spot.rect(q);
        let paint = ui.painter().with_clip_rect(ui.clip_rect().intersect(r));
        self.paint_changes(&paint, p, spot);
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
            ui.ctx().set_cursor_icon(if matches!(self.tool, Tool::Select | Tool::Highlight | Tool::Underline | Tool::Strike | Tool::Text | Tool::Edit) { egui::CursorIcon::Text } else { egui::CursorIcon::Crosshair });
        }
        let at = |q: Pos2| spot.at(q);
        self.show_fields(ui, p, spot);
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
        let mut note = None;
        if self.tool == Tool::Select && !resp.dragged() && field.is_none() && link.is_none()
            && let Some(q) = resp.hover_pos().or(resp.interact_pointer_pos())
            && let Some(n) = self.note_at(p, at(q)) {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            note = Some(n.clone());
        }
        let resp = match &note { Some(n) if !n.text.is_empty() && self.noting.is_none() => resp.on_hover_text_at_pointer(&n.text), _ => resp };
        let c = COLORS[self.color()];
        let col = Color32::from_rgb(c[0], c[1], c[2]);
        if resp.clicked() {
            self.sel = None;
            if let Some(l) = link { self.follow(l); }
            let had = self.typing.is_some() || self.editing.is_some() || self.noting.is_some();
            // Clicking the field again while its list is open closes the list.
            let same = matches!((&self.filling, &field), (Some(a), Some(b)) if a.field.id == b.id);
            self.commit_text();
            self.chosen = None;
            if let Some(f) = field.filter(|_| !same) { self.use_field(p, f); }
            if let Some(n) = note {
                self.chosen = Some((p, n.at));
                // The text of a sticky note is all there is to it.
                if n.kind == "Text" { self.write_note(); }
            }
            if let Some(q) = resp.interact_pointer_pos().filter(|_| !had) {
                match self.tool {
                    Tool::Note => self.new_note(p, at(q)),
                    Tool::Stamp => self.add_stamp(p, at(q)),
                    Tool::Area => match self.outline.as_mut().filter(|o| o.0 == p) {
                        Some((_, v)) if v.len() > 2 && (resp.double_clicked() || (spot.pos(v[0]) - q).length() < 8.0) => self.close_area(),
                        Some((_, v)) => v.push(at(q)),
                        None => self.outline = Some((p, vec![at(q)])),
                    },
                    _ => {}
                }
            }
            if self.tool == Tool::Text && !had {
                if let Some(q) = resp.interact_pointer_pos().map(at) {
                    self.straighten(p, q[1]);
                    self.typing = Some((p, q, String::new()));
                }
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
                Tool::Select | Tool::Highlight | Tool::Underline | Tool::Strike => {
                    if let (Some(a), Some(b)) = (self.nearest(p, a), self.nearest(p, b)) { self.sel = Some((p, a, b)); }
                }
                Tool::Pen => {
                    let pts = self.drag.iter().map(|q| spot.pos(*q)).collect();
                    paint.add(egui::Shape::line(pts, Stroke::new(2.0 * z, col)));
                }
                Tool::Rect => { paint.rect_stroke(to(q), 0.0, Stroke::new(1.5 * z, col), egui::StrokeKind::Middle); }
                Tool::Cover => { paint.rect_filled(to(q), 0.0, Color32::from_gray(235)); }
                Tool::Redact => { paint.rect(to(q), 0.0, red.gamma_multiply(0.25), Stroke::new(1.5, red), egui::StrokeKind::Inside); }
                Tool::Text | Tool::Note | Tool::Stamp | Tool::Distance | Tool::Area => {}
                Tool::Edit => {
                    if self.editing.is_none() && let Some(l) = self.line_at(p, a) {
                        let (x, y) = (b[0] - a[0], b[1] - a[1]);
                        let r = to([l.r[0] + x, l.r[1] + y, l.r[2] + x, l.r[3] + y]);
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
                    let ls = self.sel.filter(|s| s.0 == p).map(|s| self.lines(p, s.1, s.2)).unwrap_or_default();
                    self.apply(p, Mark::Highlight(if ls.is_empty() { vec![q] } else { ls }));
                }
                Tool::Underline | Tool::Strike => {
                    let ls = self.sel.filter(|s| s.0 == p).map(|s| self.lines(p, s.1, s.2)).unwrap_or_default();
                    if ls.is_empty() { self.msg = "There is no text here to mark. For scans, run OCR first.".into(); }
                    else { self.apply(p, if self.tool == Tool::Underline { Mark::Underline(ls) } else { Mark::Strike(ls) }); }
                }
                Tool::Distance => {
                    let (a, b) = (d[0], d[d.len() - 1]);
                    let s = self.measure.distance(a, b);
                    if (a[0] - b[0]).hypot(a[1] - b[1]) > 3.0 { self.apply(p, Mark::Distance(a, b, s)); }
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
        self.show_chosen(ui, p, spot);
        self.show_measuring(ui, p, spot, resp.hover_pos());
        self.show_noting(ui, p, spot);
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
                if let Some(o) = &self.retyping { paint.rect_filled(to(o.r), 0.0, paper); }
                let pos = r.min + vec2(o[0], o[1]) * z;
                let te = egui::TextEdit::multiline(s).font(egui::FontId::proportional(self.size * z)).text_color(col).desired_rows(1).frame(egui::Frame::NONE).hint_text("Type, then click away");
                let id = ui.put(Rect::from_min_size(pos, vec2((r.right() - pos.x).max(60.0), self.size * z * 1.3)), te);
                if s.is_empty() || self.retyping.as_mut().is_some_and(|o| std::mem::take(&mut o.focus)) { id.request_focus(); }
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

/// Today as in "30 Dec 2026".
fn today() -> String {
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    let months = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    format!("{} {} {}", t.wDay, months[(t.wMonth as usize).clamp(1, 12) - 1], t.wYear)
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
            v.faint_bg_color = if dark { Color32::from_gray(38) } else { Color32::from_gray(243) };
            v.widgets.inactive.weak_bg_fill = Color32::TRANSPARENT;
            s.spacing.button_padding = vec2(9.0, 5.0);
            // Scroll bars can always be seen, and are large enough to grab.
            let b = &mut s.spacing.scroll;
            (b.bar_width, b.floating_width, b.floating_allocated_width, b.handle_min_length) = (12.0, 7.0, 9.0, 40.0);
            (b.dormant_background_opacity, b.active_background_opacity) = (0.25, 0.4);
            (b.dormant_handle_opacity, b.active_handle_opacity) = (0.45, 0.6);
        });
    }
}

impl Drop for Folio {
    fn drop(&mut self) {
        if let Ok(mut g) = self.queue.0.lock() { g.over = true; }
        self.queue.1.notify_all();
    }
}

const DAMAGED: &str = "The list of pages in this PDF is damaged, so Folio cannot change it safely. Printing it to a new PDF gives a sound copy.";

impl Folio {
    fn draw(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        self.receive(&ctx);
        self.keys(&ctx);
        if let Some(p) = ctx.input(|i| (!i.raw.dropped_files.is_empty()).then(|| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).collect::<Vec<_>>())) { self.request_open(p); }
        // In a narrow window the page keeps some room: of the tools and the list, the one opened last stays.
        let taken = 42.0 + 226.0 + if self.contents { 260.0 } else { 140.0 };
        if !self.pages.is_empty() && self.panel_open && self.sidebar && ui.available_width() < taken + 300.0 {
            if self.sidebar && !self.sides[1] { self.panel_open = false } else { self.sidebar = false }
        }
        self.sides = [self.panel_open, self.sidebar];
        if !self.sidebar || self.contents { self.thumb_at = None; }
        let bar = egui::Frame::side_top_panel(ui.style()).inner_margin(egui::Margin::symmetric(8, 0));
        egui::Panel::top("bar").exact_size(46.0).frame(bar).show(ui, |ui| self.toolbar(ui));
        if self.find_open && !self.pages.is_empty() {
            egui::Panel::top("find").exact_size(38.0).show(ui, |ui| self.find_bar(ui));
        }
        if self.panel_open {
            let side = egui::Frame::side_top_panel(ui.style()).inner_margin(egui::Margin::symmetric(6, 0));
            egui::Panel::left("tools").exact_size(226.0).resizable(false).frame(side).show(ui, |ui| self.side(ui));
        }
        let desk = if ui.visuals().dark_mode { Color32::from_gray(16) } else { Color32::from_gray(238) };
        if !self.pages.is_empty() {
            let slim = egui::Frame::side_top_panel(ui.style()).inner_margin(egui::Margin::symmetric(4, 0));
            egui::Panel::right("rail").exact_size(42.0).resizable(false).frame(slim).show(ui, |ui| self.rail(ui));
            if self.sidebar {
                let list = self.contents;
                egui::Panel::right(if list { "contents" } else { "pages" }).exact_size(if list { 260.0 } else { 140.0 }).resizable(false).show(ui, |ui| {
                    ui.add_space(8.0);
                    if list {
                        self.contents_top(ui);
                        self.contents(ui);
                    } else {
                        self.thumbs(ui);
                    }
                });
            }
        }
        let area = ui.available_rect_before_wrap();
        egui::CentralPanel::no_frame().frame(egui::Frame::NONE.fill(desk)).show(ui, |ui| {
            if self.pages.is_empty() { self.welcome(ui) } else { self.canvas(ui) }
        });
        if !self.pages.is_empty() {
            self.dock(&ctx, area);
            self.options(&ctx, area);
        }
        self.toast(&ctx, area);
        self.dialogs(&ctx);
        self.signature_window(&ctx);
        self.update_window(&ctx);
        self.password_window(&ctx);
        self.keep_place(ctx.input(|i| i.time), false);
        // The file name first, so windows can be told apart in the taskbar.
        let name = self.path.as_ref().and_then(|p| p.file_name()).map(|n| format!("{}{} - Folio", if self.dirty { "*" } else { "" }, n.to_string_lossy()));
        let name = name.unwrap_or("Folio".into());
        if name != self.title {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(name.clone()));
            self.title = name;
        }
    }
}

/// The name under which Windows knows an installed Folio. A build made to try the setup gets another name, so that
/// it stays apart from the real one: its own entries, icons and list of places.
pub const ID: &str = match option_env!("FOLIO_ID") { Some(id) => id, None => "Folio" };

fn main() -> eframe::Result {
    let first = std::env::args_os().nth(1).unwrap_or_default();
    if first == "--uninstall" {
        uninstall::run(std::env::args_os().nth(2).is_some_and(|a| a == "--quiet"));
        return Ok(());
    }
    if first == "--register" {
        let args: Vec<String> = std::env::args().skip(2).collect();
        if let Err(e) = uninstall::register_from(&args) {
            eprintln!("{e}");
            std::process::exit(1);
        }
        return Ok(());
    }
    if let Ok(exe) = std::env::current_exe() {
        update::tidy(&exe);
        uninstall::refresh(&exe);
    }
    // "--window" asks for a new window, even if PDFs usually go to a tab of the open one.
    let mut files: Vec<PathBuf> = std::env::args_os().skip(1).map(PathBuf::from).collect();
    let own = files.first().is_some_and(|a| a.as_os_str() == "--window");
    if own { files.remove(0); }
    let name = tabs::call::name();
    let ear = if own || files.is_empty() || !store::tabs(&store::folder()) {
        tabs::call::ear(&name, false)
    } else {
        match tabs::call::answer(&name, &files) { Ok(e) => e, Err(()) => return Ok(()) }
    };
    let icon = egui::IconData { rgba: include_bytes!("../assets/folio.rgba").to_vec(), width: 64, height: 64 };
    let opt = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_icon(icon).with_inner_size([1180.0, 820.0]).with_min_inner_size([760.0, 420.0]).with_drag_and_drop(true),
        ..Default::default()
    };
    // Other PDFs opened in the same moment are taken at once, before the window is there to show them.
    let window: Arc<std::sync::OnceLock<egui::Context>> = Default::default();
    let known = window.clone();
    let calls = ear.map(|e| e.listen(move || if let Some(c) = known.get() { c.request_repaint() }));
    eframe::run_native("Folio", opt, Box::new(move |cc| {
        let _ = window.set(cc.egui_ctx.clone());
        Ok(Box::new(tabs::Tabs::new(&cc.egui_ctx, files).listen(calls)))
    }))
}

#[cfg(test)]
mod tests;
