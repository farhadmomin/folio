//! The print, text recognition and convert dialogs, and the work they start.
use crate::convert::{self, To};
use crate::pick::{From, Pick, Subset};
use crate::print::{By, Order, Poster, Scale, Turn};
use hayro::hayro_interpret::util::TransformExt;
use crate::{Bytes, Folio, edit, engine, icons, ocr, print, running, running::Kind as Running, word};
use eframe::egui::{self, RichText};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, channel};

#[derive(Clone, Copy, PartialEq)]
pub enum Sides {
    One,
    /// The printer turns the paper by itself, on its long or short edge.
    Long,
    Short,
    ByHand,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Mode {
    Usual,
    Booklet,
    Poster,
}

/// What the preview was drawn from.
#[derive(Clone, PartialEq)]
struct Shown {
    printer: usize,
    changes: usize,
    side: Vec<usize>,
    layout: print::Layout,
}

static LAST: std::sync::Mutex<Option<(String, i16, Sides, bool)>> = std::sync::Mutex::new(None);

pub struct PrintUi {
    printers: Vec<String>,
    at: usize,
    settings: Option<print::Settings>,
    /// Counts changes of the settings, so the preview knows when to redraw.
    changes: usize,
    pub sizes: Vec<print::Size>,
    pub paper: i16,
    copies: usize,
    pub layout: print::Layout,
    /// Rows and columns are typed in.
    custom: bool,
    percent: f32,
    pub sides: Sides,
    pub mode: Mode,
    /// A booklet bound on the right.
    right: bool,
    poster: Poster,
    /// The printer can turn the paper.
    two_sided: bool,
    /// The printable area in points.
    area: (f32, f32),
    fine: bool,
    /// The sheet in the preview.
    pub sheet: usize,
    pub seen: Option<(egui::TextureHandle, (f32, f32), f32)>,
    trouble: String,
    shown: Option<Shown>,
    rx: Option<Receiver<Result<print::Preview, String>>>,
}

impl PrintUi {
    fn new() -> Self {
        let (printers, at) = print::printers();
        let mut s = Self {
            printers,
            at,
            settings: None,
            changes: 0,
            sizes: vec![],
            paper: 0,
            copies: 1,
            layout: Default::default(),
            custom: false,
            percent: 100.0,
            sides: Sides::One,
            mode: Mode::Usual,
            right: false,
            poster: Poster { by: By::Sheets(2, 2), overlap: 10.0, marks: true },
            two_sided: false,
            area: (559.0, 806.0),
            fine: true,
            sheet: 0,
            seen: None,
            trouble: String::new(),
            shown: None,
            rx: None,
        };
        // The printer, paper and sides of the last print are offered again, until Folio is closed.
        let last = LAST.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some((name, ..)) = &last && let Some(i) = s.printers.iter().position(|p| p == name) {
            s.at = i;
        }
        s.printer_changed();
        if let Some((name, paper, sides, fine)) = last && s.printers.get(s.at) == Some(&name) {
            if paper != s.paper && s.sizes.iter().any(|z| z.id == paper) && let Some(old) = &s.settings {
                let new = old.with(&name, Some(paper), None);
                s.adopt(Some(new));
            }
            if sides == Sides::ByHand || s.two_sided { s.set_sides(sides); }
            s.fine = fine;
        }
        s
    }


    fn printer_changed(&mut self) {
        let Some(p) = self.printers.get(self.at) else { return };
        self.sizes = print::sizes(p);
        self.two_sided = print::two_sided(p);
        self.adopt(print::settings(p, None, false));
        self.layout.turn = Turn::Auto;
    }

    fn adopt(&mut self, s: Option<print::Settings>) {
        self.paper = s.as_ref().map_or(0, |s| s.paper());
        if let Some(a) = self.printers.get(self.at).and_then(|p| print::area(p, s.as_ref())) { self.area = a; }
        // The printer's own window can change this too.
        if self.sides != Sides::ByHand {
            self.sides = match s.as_ref().filter(|_| self.two_sided).map(|s| s.duplex()) { Some(2) => Sides::Long, Some(3) => Sides::Short, _ => Sides::One };
        }
        self.settings = s;
        self.changes += 1;
    }

    fn set_sides(&mut self, s: Sides) {
        self.sides = s;
        let way = match s { Sides::Long => 2, Sides::Short => 3, _ => 1 };
        if self.two_sided && let Some(old) = &self.settings && old.duplex() != way {
            self.settings = Some(old.with_duplex(&self.printers[self.at], way));
            self.changes += 1;
        }
    }

    fn set_mode(&mut self, m: Mode) {
        (self.mode, self.sheet) = (m, 0);
        // The halves of a booklet only meet if the paper is turned on its short edge.
        if m == Mode::Booklet { self.set_sides(if self.two_sided { Sides::Short } else { Sides::ByHand }); }
        if m == Mode::Poster { self.set_sides(Sides::One); }
    }

    /// The layout with everything that belongs to a booklet or a poster.
    pub fn effective(&self) -> print::Layout {
        match self.mode {
            Mode::Usual => self.layout,
            Mode::Booklet => print::Layout { cols: 2, rows: 1, swap: false, turn: Turn::Landscape, order: if self.right { Order::AcrossBack } else { Order::Across }, border: false, ..self.layout },
            Mode::Poster => print::Layout { cols: 1, rows: 1, poster: Some(self.poster), ..self.layout },
        }
    }

    /// The printed sides of one copy.
    fn all_sides(&self, pages: &[usize], sizes: &[(f32, f32)]) -> Vec<Vec<usize>> {
        match self.mode {
            Mode::Usual => print::sides(pages, self.layout.per_side(), 1),
            Mode::Booklet => print::booklet(pages),
            Mode::Poster => print::poster(pages, sizes, &self.effective(), self.area),
        }
    }

    /// Start a new preview if something changed, one at a time.
    fn preview(&mut self, ctx: &egui::Context, bytes: &Bytes, side: &[usize]) {
        if let Some(r) = self.rx.as_ref().and_then(|r| r.try_recv().ok()) {
            self.rx = None;
            match r {
                Ok(p) => {
                    let img = egui::ColorImage::from_rgb([p.w, p.h], &p.px);
                    self.seen = Some((ctx.load_texture("sheet", img, egui::TextureOptions::LINEAR), p.mm, p.scale));
                    self.trouble.clear();
                }
                Err(e) => (self.seen, self.trouble) = (None, e),
            }
        }
        let want = Shown { printer: self.at, changes: self.changes, side: side.to_vec(), layout: self.effective() };
        if self.rx.is_some() || self.shown.as_ref() == Some(&want) {
            return;
        }
        let (tx, rx) = channel();
        let (bytes, printer, settings, ctx) = (bytes.clone(), self.printers[self.at].clone(), self.settings.clone(), ctx.clone());
        let (side, layout) = (want.side.clone(), want.layout);
        std::thread::spawn(move || {
            let r = catch_unwind(|| print::preview(&bytes, &printer, settings.as_ref(), &side, &layout)).unwrap_or_else(|_| Err("This page could not be drawn.".into()));
            let _ = tx.send(r);
            ctx.request_repaint();
        });
        (self.shown, self.rx) = (Some(want), Some(rx));
    }

    /// Paper, orientation and size.
    fn choices(&mut self, ui: &mut egui::Ui) {
        egui::Grid::new("print").num_columns(2).spacing([14.0, 8.0]).show(ui, |ui| {
            label(ui, "Copies");
            ui.add(egui::DragValue::new(&mut self.copies).range(1..=99));
            ui.end_row();
            label(ui, "Paper size");
            let mut paper = self.paper;
            let name = self.sizes.iter().find(|s| s.id == paper).map_or("Set by the printer", |s| &s.name);
            ui.add_enabled_ui(!self.sizes.is_empty(), |ui| {
                egui::ComboBox::from_id_salt("paper").width(250.0).truncate().selected_text(name).show_ui(ui, |ui| {
                    for s in &self.sizes {
                        ui.selectable_value(&mut paper, s.id, &s.name);
                    }
                });
            });
            if paper != self.paper && let Some(s) = &self.settings {
                let new = s.with(&self.printers[self.at], Some(paper), None);
                self.adopt(Some(new));
            }
            ui.end_row();
            label(ui, "Print as");
            ui.horizontal(|ui| {
                for (m, n, hint) in [(Mode::Usual, "Pages", "One or more pages on each side"), (Mode::Booklet, "Booklet", "Fold the printed stack in the middle, and the pages follow each other"), (Mode::Poster, "Poster", "One page over several sheets, to be joined")] {
                    if ui.selectable_label(self.mode == m, n).on_hover_text(hint).clicked() && self.mode != m { self.set_mode(m); }
                }
            });
            ui.end_row();
            match self.mode {
                Mode::Usual => {}
                Mode::Booklet => {
                    label(ui, "Bound on the");
                    ui.horizontal(|ui| {
                        ui.selectable_value(&mut self.right, false, "Left");
                        ui.selectable_value(&mut self.right, true, "Right").on_hover_text("For languages written from right to left");
                    });
                    ui.end_row();
                }
                Mode::Poster => self.poster_choices(ui),
            }
            if self.mode != Mode::Booklet {
            label(ui, "Orientation");
            ui.horizontal(|ui| {
                ui.selectable_value(&mut self.layout.turn, Turn::Auto, "Auto").on_hover_text("Turns the paper so the pages come out largest");
                ui.selectable_value(&mut self.layout.turn, Turn::Portrait, "Portrait");
                ui.selectable_value(&mut self.layout.turn, Turn::Landscape, "Landscape");
            });
            ui.end_row();
            }
            if self.mode == Mode::Usual {
            label(ui, "Pages per sheet");
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                for n in [1, 2, 4, 6, 9, 16] {
                    if ui.selectable_label(!self.custom && self.layout.per_side() == n, n.to_string()).clicked() {
                        (self.layout, self.custom, self.sheet) = (self.layout.sheet_of(n), false, 0);
                    }
                }
                if ui.selectable_label(self.custom, "Custom").clicked() {
                    (self.custom, self.layout.swap, self.sheet) = (true, false, 0);
                }
            });
            ui.end_row();
            if self.custom {
                ui.label("");
                ui.horizontal(|ui| {
                    let a = ui.add(egui::DragValue::new(&mut self.layout.cols).range(1..=10));
                    ui.label("across by");
                    let b = ui.add(egui::DragValue::new(&mut self.layout.rows).range(1..=10));
                    ui.label("down");
                    if a.changed() || b.changed() { self.sheet = 0; }
                });
                ui.end_row();
            }
            if self.layout.per_side() == 1 {
                label(ui, "Scale");
                ui.horizontal(|ui| {
                    let s = &mut self.layout.scale;
                    ui.selectable_value(s, Scale::Fit, "Fit").on_hover_text("As large as the paper allows");
                    ui.selectable_value(s, Scale::Actual, "Actual size");
                    ui.selectable_value(s, Scale::Shrink, "Shrink").on_hover_text("Actual size, but pages too large for the paper are made smaller");
                    if ui.selectable_label(matches!(s, Scale::Percent(_)), "Custom").clicked() { *s = Scale::Percent(self.percent); }
                    if let Scale::Percent(p) = s {
                        ui.add(egui::DragValue::new(p).range(10.0..=400.0).speed(1.0).max_decimals(0).suffix("%"));
                        self.percent = *p;
                    }
                });
                ui.end_row();
            } else {
                label(ui, "Page order");
                let o = &mut self.layout.order;
                let names = [(Order::Across, "Across, then down"), (Order::AcrossBack, "Across from the right"), (Order::Down, "Down, then across"), (Order::DownBack, "Down from the right")];
                egui::ComboBox::from_id_salt("order").width(180.0).selected_text(names.iter().find(|n| n.0 == *o).unwrap().1).show_ui(ui, |ui| {
                    for (v, n) in names { ui.selectable_value(o, v, n); }
                });
                ui.end_row();
                ui.label("");
                ui.checkbox(&mut self.layout.border, "Border around each page");
                ui.end_row();
            }
            }
            if self.mode != Mode::Poster {
                label(ui, "Paper sides");
                let (mut s, both) = (self.sides, matches!(self.sides, Sides::Long | Sides::Short));
                ui.horizontal(|ui| {
                    ui.selectable_value(&mut s, Sides::One, "One side");
                    if self.two_sided && ui.selectable_label(both, "Both sides").on_hover_text("The printer turns the paper by itself").clicked() && !both {
                        s = if self.mode == Mode::Booklet { Sides::Short } else { Sides::Long };
                    }
                    ui.selectable_value(&mut s, Sides::ByHand, "Both sides by hand").on_hover_text("Prints the fronts, then waits while you turn the stack over");
                });
                ui.end_row();
                if both && self.mode == Mode::Usual {
                    ui.label("");
                    ui.horizontal(|ui| {
                        ui.selectable_value(&mut s, Sides::Long, "Turn on the long edge").on_hover_text("Like a book, for upright pages");
                        ui.selectable_value(&mut s, Sides::Short, "On the short edge").on_hover_text("Like a book, for pages that lie on their side");
                    });
                    ui.end_row();
                }
                if s != self.sides { self.set_sides(s); }
            }
            label(ui, "Quality");
            ui.horizontal(|ui| {
                ui.selectable_value(&mut self.fine, true, "Fine").on_hover_text("Up to 600 dpi");
                ui.selectable_value(&mut self.fine, false, "Fast").on_hover_text("Up to 300 dpi");
            });
            ui.end_row();
        });
    }

    fn poster_choices(&mut self, ui: &mut egui::Ui) {
        let p = &mut self.poster;
        label(ui, "Size");
        ui.horizontal(|ui| {
            if ui.selectable_label(matches!(p.by, By::Sheets(..)), "Fill").on_hover_text("As large as this many sheets allow").clicked() { p.by = By::Sheets(2, 2); }
            if ui.selectable_label(matches!(p.by, By::Percent(_)), "Exact").on_hover_text("As many sheets as this size needs. 100% prints a plan at its own scale").clicked() { p.by = By::Percent(100.0); }
            match &mut p.by {
                By::Sheets(c, r) => {
                    ui.add(egui::DragValue::new(c).range(1..=20));
                    ui.label("across by");
                    ui.add(egui::DragValue::new(r).range(1..=20));
                    ui.label("down");
                }
                By::Percent(k) => { ui.add(egui::DragValue::new(k).range(10.0..=2000.0).speed(1.0).max_decimals(0).suffix("%")); }
            }
        });
        ui.end_row();
        label(ui, "Overlap");
        ui.horizontal(|ui| {
            ui.add(egui::DragValue::new(&mut p.overlap).range(0.0..=50.0).speed(0.2).max_decimals(0).suffix(" mm"));
            ui.checkbox(&mut p.marks, "Cut marks").on_hover_text("Cut one sheet at its marks and lay it on the marks of the next");
        });
        ui.end_row();
    }

    fn picture(&mut self, ui: &mut egui::Ui, count: usize) {
        let (r, _) = ui.allocate_exact_size(egui::vec2(260.0, 300.0), egui::Sense::hover());
        ui.painter().rect_filled(r, 8.0, if ui.visuals().dark_mode { egui::Color32::from_gray(16) } else { egui::Color32::from_gray(236) });
        let small = egui::FontId::proportional(12.0);
        if let Some((t, _, _)) = &self.seen {
            let s = t.resolution_vec2();
            let s = s * ((r.width() - 24.0) / s.x).min((r.height() - 24.0) / s.y);
            let sheet = egui::Rect::from_center_size(r.center(), s);
            ui.painter().rect_filled(sheet.translate(egui::vec2(1.5, 2.0)), 0.0, egui::Color32::from_black_alpha(40));
            ui.painter().image(t.id(), sheet, egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0)), egui::Color32::WHITE);
        } else {
            let text = if self.trouble.is_empty() { "Drawing the preview…" } else { &self.trouble };
            ui.painter().text(r.center(), egui::Align2::CENTER_CENTER, text, small, ui.visuals().weak_text_color());
        }
        ui.horizontal(|ui| {
            ui.add_enabled_ui(self.sheet > 0, |ui| if icons::button(ui, icons::UP, "Previous sheet", "", false).clicked() { self.sheet -= 1; });
            ui.add_enabled_ui(self.sheet + 1 < count, |ui| if icons::button(ui, icons::DOWN, "Next sheet", "", false).clicked() { self.sheet += 1; });
            ui.label(format!("Side {} of {count}", self.sheet + 1));
        });
        if let Some((_, mm, k)) = &self.seen {
            ui.label(RichText::new(format!("Paper {:.0} × {:.0} mm, pages at {:.0}%", mm.0, mm.1, k * 100.0)).weak());
        }
    }
}

pub enum Dialog {
    Print(Box<PrintUi>),
    /// Waiting for the stack to be turned over. Holds the job for the backs.
    Turn(print::Job, bool),
    Ocr { languages: Vec<(String, String)>, at: usize, skip: bool },
    Convert { to: To, dpi: f32 },
    Protect(crate::protect::Protect),
    Header(Box<running::Header>),
    Watermark(Box<running::Watermark>),
    Certify(Box<crate::certify::Certify>),
}

pub enum Done {
    Message(String),
    Turn(print::Job),
    /// The backs were not printed, so they are offered again.
    Backs(print::Job, bool, String),
    Words(Vec<(usize, Vec<ocr::Word>)>),
    /// A new, unsaved document.
    New(Vec<u8>),
    Compared(crate::compare::Compared),
}

pub struct Work {
    label: &'static str,
    total: usize,
    done: Arc<AtomicUsize>,
    cancel: Arc<AtomicBool>,
    rx: Receiver<Result<Done, String>>,
    /// It can be stopped although there is nothing to count.
    stop: bool,
}

impl Work {
    pub fn can_cancel(&self) -> bool {
        self.total > 0 || self.stop
    }
}

impl Folio {
    pub fn start(
        &mut self,
        ctx: &egui::Context,
        label: &'static str,
        total: usize,
        f: impl FnOnce(&AtomicUsize, &AtomicBool) -> Result<Done, String> + Send + 'static,
    ) {
        let (tx, rx) = channel();
        let (done, cancel) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicBool::new(false)));
        let (d, c, ctx) = (done.clone(), cancel.clone(), ctx.clone());
        std::thread::spawn(move || {
            let r = catch_unwind(AssertUnwindSafe(|| f(&d, &c))).unwrap_or_else(|_| Err("Something in this file could not be processed.".into()));
            let _ = tx.send(r);
            ctx.request_repaint();
        });
        self.dialog = None;
        self.msg.clear();
        self.work = Some(Work { label, total, done, cancel, rx, stop: false });
    }

    pub fn open_print(&mut self) {
        self.pick = Pick::default();
        self.dialog = Some(Dialog::Print(Box::new(PrintUi::new())));
    }

    pub fn open_ocr(&mut self) {
        if !self.may(lopdf::Permissions::MODIFIABLE, "changes") { return; }
        self.pick = Pick::default();
        self.dialog = Some(Dialog::Ocr { languages: ocr::languages(), at: 0, skip: true });
    }

    pub fn open_header(&mut self) {
        self.pick = Pick::default();
        self.dialog = Some(Dialog::Header(Default::default()));
    }

    pub fn open_watermark(&mut self) {
        self.pick = Pick::default();
        self.dialog = Some(Dialog::Watermark(Default::default()));
    }

    pub fn open_convert(&mut self, to: To) {
        self.pick = Pick::default();
        self.dialog = Some(Dialog::Convert { to, dpi: 150.0 });
    }

    pub fn import(&mut self, ctx: &egui::Context, files: Vec<PathBuf>) {
        if files.len() == 1 && convert::is(&files[0], convert::WORD) {
            self.start(ctx, "Converting with Word", 0, move |_, c| convert::word(&files[0], c).map(Done::New));
            if let Some(w) = &mut self.work { w.stop = true; }
        } else {
            self.start(ctx, "Reading pictures", files.len(), move |d, c| convert::pictures(&files, d, c).map(Done::New));
        }
    }

    fn send(&mut self, ctx: &egui::Context, job: print::Job, bytes: Bytes, backs: Option<print::Job>) {
        self.start(ctx, "Printing", job.sides.len(), move |d, c| {
            print::run(&bytes, &job, d, c)?;
            Ok(match backs {
                Some(b) => Done::Turn(b),
                None => Done::Message(format!("Sent to {}", job.printer)),
            })
        });
    }

    fn finish(&mut self, r: Result<Done, String>) {
        match r {
            Err(e) => self.msg = e,
            Ok(Done::Message(m)) => self.msg = m,
            Ok(Done::Turn(b)) => self.dialog = Some(Dialog::Turn(b, true)),
            Ok(Done::Backs(b, reverse, why)) => (self.dialog, self.msg) = (Some(Dialog::Turn(b, reverse)), why),
            Ok(Done::New(b)) => {
                if self.show(Arc::new(b)) {
                    (self.undo, self.redo, self.path, self.dirty, self.lock) = (vec![], vec![], None, true, None);
                    self.compared = None;
                    (self.cur, self.goto) = (0, Some(0));
                    self.turns.fill(0);
                    self.msg = "Converted. Save to keep the PDF.".into();
                }
            }
            Ok(Done::Words(w)) => self.add_words(w),
            Ok(Done::Compared(c)) => self.show_changes(c),
        }
    }

    pub fn add_words(&mut self, found: Vec<(usize, Vec<ocr::Word>)>) {
        let (pages, words) = (found.len(), found.iter().map(|f| f.1.len()).sum::<usize>());
        if words == 0 {
            self.msg = "No new text was found on these pages.".into();
            return;
        }
        let tf: Vec<_> = self.pages.iter().map(|p| p.1).collect();
        let mut lost = 0;
        self.edit(|d| {
            for (n, w) in &found {
                lost += edit::text_layer(d, *n, tf[*n], w)?;
            }
            Ok(())
        });
        if self.msg.is_empty() {
            self.msg = format!("Recognized {words} words on {pages} page{}. Save to keep them.", if pages == 1 { "" } else { "s" });
            if lost > 0 {
                self.msg += &format!(" {lost} characters could not be stored.");
            }
        }
    }

    /// The page choices shared by every dialog. Returns the pages, or what is wrong.
    pub fn choose_pages(&mut self, ui: &mut egui::Ui, reverse: bool) -> Result<Vec<usize>, String> {
        let p = &mut self.pick;
        ui.label(RichText::new("Pages").strong());
        ui.horizontal(|ui| {
            ui.radio_value(&mut p.from, From::All, "All");
            ui.radio_value(&mut p.from, From::Current, format!("Current ({})", self.cur + 1));
            ui.radio_value(&mut p.from, From::Range, "Range");
            let r = ui.add(egui::TextEdit::singleline(&mut p.range).hint_text("1-5, 8, 11-").desired_width(110.0));
            if r.has_focus() {
                p.from = From::Range;
            }
        });
        ui.horizontal(|ui| {
            ui.selectable_value(&mut p.subset, Subset::Every, "Odd and even");
            ui.selectable_value(&mut p.subset, Subset::Odd, "Odd only");
            ui.selectable_value(&mut p.subset, Subset::Even, "Even only");
            if reverse {
                ui.checkbox(&mut p.reverse, "Reverse order");
            }
        });
        p.pages(self.cur, self.pages.len())
    }

    pub fn dialogs(&mut self, ctx: &egui::Context) {
        if let Some(w) = &self.work {
            if let Ok(r) = w.rx.try_recv() {
                self.work = None;
                self.finish(r);
            }
        }
        if let Some(w) = &self.work {
            egui::Modal::new(egui::Id::unique("work")).frame(card(ctx)).show(ctx, |ui| {
                ui.set_width(280.0);
                let n = w.done.load(Ordering::Relaxed);
                ui.label(RichText::new(w.label).strong());
                ui.add_space(6.0);
                if w.total > 0 {
                    ui.add(egui::ProgressBar::new(n as f32 / w.total as f32).text(format!("{n} of {}", w.total)));
                } else {
                    ui.spinner();
                }
                if w.can_cancel() {
                    ui.add_space(6.0);
                    let stopping = w.cancel.load(Ordering::Relaxed);
                    if ui.add_enabled(!stopping, egui::Button::new(if stopping { "Stopping" } else { "Cancel" })).clicked() {
                        w.cancel.store(true, Ordering::Relaxed);
                    }
                }
            });
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
            return;
        }
        let Some(mut dialog) = self.dialog.take() else { return };
        let mut close = false;
        let mut go: Option<Box<dyn FnOnce(&mut Self)>> = None;
        let Some(bytes) = self.bytes.clone() else { return };
        let title = self.path.as_ref().and_then(|p| p.file_name()).map_or("Folio document".into(), |n| n.to_string_lossy().into_owned());
        let r = egui::Modal::new(egui::Id::unique(("dialog", std::mem::discriminant(&dialog)))).frame(card(ctx)).show(ctx, |ui| {
            ui.set_width(match dialog { Dialog::Print(_) => 720.0, Dialog::Header(_) | Dialog::Watermark(_) => 650.0, _ => 430.0 });
            ui.spacing_mut().item_spacing.y = 8.0;
            ui.spacing_mut().interact_size.y = 25.0;
            let fill = if ui.visuals().dark_mode { egui::Color32::from_gray(52) } else { egui::Color32::from_gray(232) };
            ui.visuals_mut().widgets.inactive.weak_bg_fill = fill;
            let (mut ready, mut verb) = (true, "Print");
            // The pages as they are drawn, which is how they are put on paper.
            let sizes: Vec<(f32, f32)> = self.pages.iter().map(|p| (p.0[0], p.0[1])).collect();
            match &mut dialog {
                Dialog::Print(o) => {
                    ui.heading("Print");
                    // The settings scroll in a low window, and the buttons below stay in view.
                    let height = (ctx.content_rect().height() - 170.0).max(160.0);
                    let mut pages = Err(String::new());
                    egui::ScrollArea::vertical().max_height(height).show(ui, |ui| {
                        ui.horizontal_top(|ui| {
                            ui.vertical(|ui| {
                                ui.set_width(430.0);
                                if o.printers.is_empty() {
                                    ui.label("Windows has no printers set up.");
                                    ready = false;
                                } else {
                                    ui.horizontal(|ui| {
                                        let before = o.at;
                                        egui::ComboBox::from_id_salt("printer").width(290.0).truncate().selected_text(&o.printers[o.at]).show_ui(ui, |ui| {
                                            for (i, p) in o.printers.iter().enumerate() {
                                                ui.selectable_value(&mut o.at, i, p);
                                            }
                                        });
                                        if o.at != before {
                                            o.printer_changed();
                                        }
                                        if ui.button("Properties…").on_hover_text("Opens the printer's own settings, such as the tray").clicked()
                                            && let Some(s) = print::settings(&o.printers[o.at], o.settings.as_ref(), true) {
                                            if o.settings.as_ref().is_some_and(|b| b.landscape() != s.landscape()) {
                                                o.layout.turn = if s.landscape() { Turn::Landscape } else { Turn::Portrait };
                                            }
                                            o.adopt(Some(s));
                                        }
                                    });
                                }
                                pages = self.choose_pages(ui, true);
                                ui.separator();
                                o.choices(ui);
                            });
                            if ready && let Ok(v) = &pages {
                                ui.vertical(|ui| {
                                    let all = o.all_sides(v, &sizes);
                                    o.sheet = o.sheet.min(all.len() - 1);
                                    o.preview(ctx, &bytes, &all[o.sheet]);
                                    o.picture(ui, all.len());
                                });
                            }
                        });
                    });
                    match pages {
                        Err(e) => {
                            ui.colored_label(ui.visuals().error_fg_color, e);
                            ready = false;
                        }
                        Ok(v) if ready => {
                            let mut one = o.all_sides(&v, &sizes);
                            let sheets = o.copies * if o.sides == Sides::One { one.len() } else { one.len().div_ceil(2) };
                            ui.label(RichText::new(format!("{} page{} on {sheets} sheet{} of paper", v.len(), s(v.len()), s(sheets))).weak());
                            let mut job = print::Job {
                                printer: o.printers[o.at].clone(),
                                settings: o.settings.clone(),
                                name: title.clone(),
                                sides: vec![],
                                layout: o.effective(),
                                max_dpi: if o.fine { 600.0 } else { 300.0 },
                                output: None,
                            };
                            let mut backs = None;
                            if o.sides == Sides::ByHand && one.len() > 1 {
                                let (f, b) = print::by_hand(&one, o.copies, false);
                                job.sides = f;
                                // Booklets lie on their side, so turning the stack like a page puts the backs upside down.
                                backs = Some(print::Job { sides: b, layout: print::Layout { flip: o.mode == Mode::Booklet, ..job.layout }, ..job.clone() });
                            } else {
                                // The next copy starts on a new sheet.
                                if matches!(o.sides, Sides::Long | Sides::Short) && one.len() % 2 == 1 { one.push(vec![]); }
                                job.sides = (0..o.copies).flat_map(|_| one.clone()).collect();
                            }
                            let ctx = ctx.clone();
                            let chosen = o.printers.get(o.at).cloned().map(|p| (p, o.paper, o.sides, o.fine));
                            go = Some(Box::new(move |me| {
                                // Kept for the next print.
                                *LAST.lock().unwrap_or_else(|e| e.into_inner()) = chosen;
                                me.send(&ctx, job, bytes, backs)
                            }));
                        }
                        Ok(_) => {}
                    }
                }
                Dialog::Turn(job, reverse) => {
                    ui.heading("Turn the stack over");
                    ui.label("The fronts are done. When the printer stops, put the whole stack back in the tray with the blank side ready to print, then continue.");
                    ui.checkbox(reverse, "Print the last sheet first").on_hover_text("Right for most printers that deliver pages face down");
                    ui.checkbox(&mut job.layout.flip, "Print the backs upside down").on_hover_text("Needed for booklets and wide pages if you turn the stack over its long edge");
                    ui.label(RichText::new("New to this printer? Try a 4-page print first to learn which way the stack goes.").weak());
                    verb = "Print backs";
                    let (again, mut job, ctx, reverse) = (job.clone(), job.clone(), ctx.clone(), *reverse);
                    if reverse {
                        job.sides.reverse();
                    }
                    go = Some(Box::new(move |me| {
                        me.start(&ctx, "Printing", job.sides.len(), move |d, c| {
                            Ok(match print::run(&bytes, &job, d, c) {
                                Ok(()) => Done::Message(format!("Sent to {}", job.printer)),
                                // The fronts are on paper already.
                                Err(e) => Done::Backs(again, reverse, e),
                            })
                        })
                    }));
                }
                Dialog::Ocr { languages, at, skip } => {
                    ui.heading("Recognize text");
                    ui.label("Makes scanned pages searchable and lets you copy from them. The page looks the same. This runs on your PC.");
                    verb = "Recognize";
                    if languages.is_empty() {
                        ui.label("Windows has no recognition language installed. Add one in Settings, under Time & language.");
                        ready = false;
                    } else {
                        ui.horizontal(|ui| {
                            ui.label("Language");
                            egui::ComboBox::from_id_salt("language").width(240.0).selected_text(&languages[*at].1).show_ui(ui, |ui| {
                                for (i, l) in languages.iter().enumerate() {
                                    ui.selectable_value(at, i, &l.1);
                                }
                            });
                        });
                    }
                    let pages = self.choose_pages(ui, false);
                    ui.checkbox(skip, "Skip pages that already have text");
                    match pages {
                        Err(e) => {
                            ui.colored_label(ui.visuals().error_fg_color, e);
                            ready = false;
                        }
                        Ok(mut v) if ready => {
                            v.sort();
                            v.dedup();
                            let (lang, skip, ctx) = (languages[*at].0.clone(), *skip, ctx.clone());
                            go = Some(Box::new(move |me| {
                                me.start(&ctx, "Recognizing text", v.len(), move |d, c| ocr::run(&bytes, &v, &lang, skip, d, c).map(Done::Words))
                            }));
                        }
                        Ok(_) => {}
                    }
                }
                Dialog::Convert { to, dpi } => {
                    ui.heading("Convert");
                    verb = "Convert…";
                    ui.horizontal(|ui| {
                        for (t, n) in [(To::Word, "Word"), (To::Text, "Text"), (To::Png, "PNG images"), (To::Jpeg, "JPEG images"), (To::Pdf, "PDF")] {
                            ui.selectable_value(to, t, n);
                        }
                    });
                    let pages = self.choose_pages(ui, false);
                    if matches!(to, To::Png | To::Jpeg) {
                        ui.horizontal(|ui| {
                            ui.label("Resolution");
                            for d in [96.0, 150.0, 300.0] {
                                ui.selectable_value(dpi, d, format!("{d:.0} dpi"));
                            }
                        });
                    } else if *to == To::Pdf {
                        ui.label(RichText::new("Saves the chosen pages as a separate PDF.").weak());
                    } else {
                        let note = if *to == To::Word { "Gives a Word file that looks like the PDF, with its columns, lists, tables, pictures, headers and footers. It is a close copy, not an exact one." } else { "Plain text only." };
                        ui.label(RichText::new(format!("{note} For scans, run OCR first.")).weak());
                    }
                    match pages {
                        Err(e) => {
                            ui.colored_label(ui.visuals().error_fg_color, e);
                            ready = false;
                        }
                        Ok(v) => {
                            let (to, dpi, ctx) = (*to, *dpi, ctx.clone());
                            go = Some(Box::new(move |me| me.convert(&ctx, bytes, v, to, dpi)));
                        }
                    }
                }
                Dialog::Header(h) => {
                    verb = "Add";
                    match low(ui, |ui| self.header_ui(ui, h)) {
                        Err(e) => {
                            if !e.is_empty() { ui.colored_label(ui.visuals().error_fg_color, e); }
                            ready = false;
                        }
                        Ok(v) => {
                            close = self.remove_running(ui, Running::Header, &v);
                            let h = h.clone();
                            go = Some(Box::new(move |me| me.add_header(&h, &v)));
                        }
                    }
                }
                Dialog::Watermark(h) => {
                    verb = "Add";
                    match low(ui, |ui| self.watermark_ui(ui, h)) {
                        Err(e) => {
                            if !e.is_empty() { ui.colored_label(ui.visuals().error_fg_color, e); }
                            ready = false;
                        }
                        Ok(v) => {
                            close = self.remove_running(ui, Running::Watermark, &v);
                            let h = h.clone();
                            go = Some(Box::new(move |me| me.add_watermark(&h, &v)));
                        }
                    }
                }
                Dialog::Certify(c) => {
                    verb = "Sign";
                    ready = low(ui, |ui| self.certify_ui(ui, c));
                    // The certificate cannot be copied, so the dialog itself is handed over below.
                    go = Some(Box::new(|_| {}));
                }
                Dialog::Protect(p) => {
                    verb = "Protect";
                    let now = self.lock.is_some();
                    match p.ui(ui, now) {
                        Err(e) => {
                            if !e.is_empty() { ui.colored_label(ui.visuals().error_fg_color, e); }
                            ready = false;
                        }
                        Ok(()) => {
                            let p = p.clone();
                            go = Some(Box::new(move |me| me.protect(&p)));
                        }
                    }
                    if now && ui.button("Remove the password").clicked() {
                        self.remove_password();
                        close = true;
                    }
                }
            }
            ui.add_space(4.0);
            let mut run = false;
            // A row takes only its own height, so the window can become smaller again.
            ui.horizontal(|ui| ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let b = egui::Button::new(RichText::new(verb).color(egui::Color32::WHITE)).fill(crate::ACCENT);
                run = ui.add_enabled(ready && go.is_some(), b).clicked();
                close |= ui.button("Cancel").clicked();
            }));
            run
        });
        let run = r.inner;
        // A stray click must not lose the second half of a two-sided print.
        let dismissed = r.should_close() && !matches!(dialog, Dialog::Turn(..));
        let old = if !close && !dismissed && !run {
            self.dialog = Some(dialog);
            None
        } else {
            Some(dialog)
        };
        if run {
            let ver = self.ver;
            if let Some(Dialog::Certify(c)) = &old { self.certify(c); }
            if let Some(g) = go {
                g(self);
            }
            // Nothing came of it, so the choices are still there to try again.
            let failed = match &old {
                Some(Dialog::Certify(_)) => self.ver == ver,
                Some(Dialog::Convert { .. }) => self.work.is_none(),
                _ => false,
            };
            if failed && self.dialog.is_none() { self.dialog = old; }
        }
    }

    fn convert(&mut self, ctx: &egui::Context, bytes: Bytes, pages: Vec<usize>, to: To, dpi: f32) {
        // The kind may have been changed in the dialog, and not every kind is allowed for every PDF.
        let need = if to == To::Pdf { lopdf::Permissions::empty() } else { lopdf::Permissions::COPYABLE };
        if !self.may(need, "copying") { return; }
        let stem = self.path.as_ref().and_then(|p| p.file_stem()).map_or("document".into(), |s| s.to_string_lossy().into_owned());
        if matches!(to, To::Png | To::Jpeg) {
            let Some(dir) = rfd::FileDialog::new().set_title("Folder for the images").pick_folder() else { return };
            match convert::image_names(&dir, &stem, &pages, to) {
                Err(e) => self.msg = e,
                Ok(names) => self.start(ctx, "Converting", names.len(), move |d, c| {
                    convert::images(&bytes, &pages, &names, dpi, d, c)?;
                    Ok(Done::Message(format!("Saved {} image{}", names.len(), s(names.len()))))
                }),
            }
            return;
        }
        let name = match to { To::Word => "Word document", To::Pdf => "PDF", _ => "Text file" };
        let stem = if to == To::Pdf { format!("{stem}-pages") } else { stem };
        let Some(out) = rfd::FileDialog::new().add_filter(name, &[to.ext()]).set_file_name(format!("{stem}.{}", to.ext())).save_file() else { return };
        // Taking pages out is one step, so there is nothing to count.
        self.start(ctx, "Converting", if to == To::Pdf { 0 } else { pages.len() }, move |d, c| {
            let data = document(&bytes, &pages, to, d, c)?;
            if c.load(Ordering::Relaxed) {
                return Err("Conversion cancelled.".into());
            }
            std::fs::write(&out, data).map_err(|e| format!("Could not save: {e}"))?;
            Ok(Done::Message(format!("Saved {}", out.file_name().unwrap_or_default().to_string_lossy())))
        });
    }
}

/// The text of some pages as a Word or text file.
pub fn document(bytes: &Bytes, pages: &[usize], to: To, done: &AtomicUsize, cancel: &AtomicBool) -> Result<Vec<u8>, String> {
    if to == To::Pdf {
        return edit::extract(&edit::load(bytes)?, pages);
    }
    let pdf = engine::open(bytes)?;
    let cache = hayro::RenderCache::new();
    let (mut all, mut sheets) = (vec![], vec![]);
    // Word files also get fonts and links.
    let mut book = word::Book::default();
    let doc = if to == To::Word { edit::load(bytes).ok() } else { None };
    let ids = doc.as_ref().map(edit::pages).unwrap_or_default();
    let links = if to == To::Word { crate::links::read(bytes).links } else { Default::default() };
    for &p in pages {
        if cancel.load(Ordering::Relaxed) {
            return Err("Conversion cancelled.".into());
        }
        let page = pdf.pages().get(p).ok_or("Page not found")?;
        if to == To::Word {
            let told = match (&doc, ids.get(p)) {
                (Some(d), Some(id)) => crate::retype::told(d, page, *id, &mut book.faces),
                _ => Default::default(),
            };
            let tf = page.initial_transform(true).to_kurbo();
            let web = |l: &crate::links::Link| if let crate::links::Target::Web(u) = &l.to { Some((crate::links::on_screen(l.r, tf), u.clone())) } else { None };
            let links: Vec<_> = links.get(&p).into_iter().flatten().filter_map(web).collect();
            // One page that cannot be read must not look like a fault of the whole file.
            let read = catch_unwind(AssertUnwindSafe(|| word::read(page, &cache, &told, &links, &mut book)));
            sheets.push(read.map_err(|_| format!("Page {} could not be converted. Leave it out with a page range.", p + 1))?);
        } else {
            all.push(engine::text_of(page));
        }
        done.fetch_add(1, Ordering::Relaxed);
    }
    let empty = if to == To::Word { sheets.iter().all(|s| s.scan || s.empty()) } else { all.iter().flatten().all(|c| c.s.trim().is_empty()) };
    if empty {
        return Err("These pages hold no text. If they are scans, run OCR first.".into());
    }
    Ok(if to == To::Word { crate::docx::docx(sheets, book) } else { convert::text(&all) })
}

/// The name of a setting, level with the choices beside it.
fn label(ui: &mut egui::Ui, s: &str) {
    ui.spacing_mut().interact_size.y = 25.0;
    ui.horizontal(|ui| ui.label(s));
}

/// In a low window the choices scroll, and the buttons below stay in view.
fn low<R>(ui: &mut egui::Ui, f: impl FnOnce(&mut egui::Ui) -> R) -> R {
    let height = (ui.ctx().content_rect().height() - 120.0).max(160.0);
    egui::ScrollArea::vertical().max_height(height).show(ui, f).inner
}

/// The panel behind every dialog.
pub fn card(ctx: &egui::Context) -> egui::Frame {
    let theme = ctx.theme();
    egui::Frame::popup(&ctx.style_of(theme)).inner_margin(20).corner_radius(12)
}

fn s(n: usize) -> &'static str {
    if n == 1 { "" } else { "s" }
}
