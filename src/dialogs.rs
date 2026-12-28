//! The print, text recognition and convert dialogs, and the work they start.
use crate::convert::{self, To};
use crate::pick::{From, Pick, Subset};
use crate::{Bytes, Folio, edit, engine, ocr, print, word};
use eframe::egui::{self, RichText};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, channel};

#[derive(Clone, Copy, PartialEq)]
pub enum Sides {
    One,
    ByHand,
}

pub struct PrintUi {
    printers: Vec<String>,
    at: usize,
    settings: Option<print::Settings>,
    copies: usize,
    pub per_side: usize,
    pub sides: Sides,
    actual: bool,
    fine: bool,
}

pub enum Dialog {
    Print(PrintUi),
    /// Waiting for the stack to be turned over. Holds the job for the backs.
    Turn(print::Job, bool),
    Ocr { languages: Vec<(String, String)>, at: usize, skip: bool },
    Convert { to: To, dpi: f32 },
}

pub enum Done {
    Message(String),
    Turn(print::Job),
    Words(Vec<(usize, Vec<ocr::Word>)>),
    /// A new, unsaved document.
    New(Vec<u8>),
}

pub struct Work {
    label: &'static str,
    total: usize,
    done: Arc<AtomicUsize>,
    cancel: Arc<AtomicBool>,
    rx: Receiver<Result<Done, String>>,
}

impl Work {
    pub fn can_cancel(&self) -> bool {
        self.total > 0
    }
}

impl Folio {
    fn start(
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
        self.work = Some(Work { label, total, done, cancel, rx });
    }

    pub fn open_print(&mut self) {
        let (printers, at) = print::printers();
        self.pick = Pick::default();
        self.dialog = Some(Dialog::Print(PrintUi { printers, at, settings: None, copies: 1, per_side: 1, sides: Sides::One, actual: false, fine: true }));
    }

    pub fn open_ocr(&mut self) {
        self.pick = Pick::default();
        self.dialog = Some(Dialog::Ocr { languages: ocr::languages(), at: 0, skip: true });
    }

    pub fn open_convert(&mut self) {
        self.pick = Pick::default();
        self.dialog = Some(Dialog::Convert { to: To::Word, dpi: 150.0 });
    }

    pub fn import(&mut self, ctx: &egui::Context, files: Vec<PathBuf>) {
        if files.len() == 1 && convert::is(&files[0], convert::WORD) {
            self.start(ctx, "Converting with Word", 0, move |_, _| convert::from_word(&files[0]).map(Done::New));
        } else {
            self.start(ctx, "Reading pictures", 0, move |_, _| convert::from_images(&files).map(Done::New));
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
            Ok(Done::New(b)) => {
                if self.show(Arc::new(b)) {
                    (self.undo, self.redo, self.path, self.dirty) = (vec![], vec![], None, true);
                    (self.cur, self.goto) = (0, Some(0));
                    self.msg = "Converted. Save to keep the PDF.".into();
                }
            }
            Ok(Done::Words(w)) => self.add_words(w),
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
    fn choose_pages(&mut self, ui: &mut egui::Ui, reverse: bool) -> Result<Vec<usize>, String> {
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
                    ui.add_space(6.0);
                    let stopping = w.cancel.load(Ordering::Relaxed);
                    if ui.add_enabled(!stopping, egui::Button::new(if stopping { "Stopping" } else { "Cancel" })).clicked() {
                        w.cancel.store(true, Ordering::Relaxed);
                    }
                } else {
                    ui.spinner();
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
        let r = egui::Modal::new(egui::Id::unique("dialog")).frame(card(ctx)).show(ctx, |ui| {
            ui.set_width(430.0);
            ui.spacing_mut().item_spacing.y = 8.0;
            let (mut ready, mut verb) = (true, "Print");
            match &mut dialog {
                Dialog::Print(o) => {
                    ui.heading("Print");
                    if o.printers.is_empty() {
                        ui.label("Windows has no printers set up.");
                        ready = false;
                    } else {
                        ui.horizontal(|ui| {
                            let before = o.at;
                            egui::ComboBox::from_id_salt("printer").width(260.0).selected_text(&o.printers[o.at]).show_ui(ui, |ui| {
                                for (i, p) in o.printers.iter().enumerate() {
                                    ui.selectable_value(&mut o.at, i, p);
                                }
                            });
                            if o.at != before {
                                o.settings = None;
                            }
                            if ui.button("Paper and tray…").on_hover_text("Opens the printer's own settings").clicked() {
                                if let Some(s) = print::settings(&o.printers[o.at], o.settings.as_ref(), true) {
                                    o.settings = Some(s);
                                }
                            }
                        });
                    }
                    let pages = self.choose_pages(ui, true);
                    ui.separator();
                    egui::Grid::new("print").num_columns(2).spacing([18.0, 8.0]).show(ui, |ui| {
                        ui.label("Copies");
                        ui.add(egui::DragValue::new(&mut o.copies).range(1..=99));
                        ui.end_row();
                        ui.label("Pages per side");
                        ui.horizontal(|ui| {
                            for n in [1, 2, 4] {
                                ui.selectable_value(&mut o.per_side, n, n.to_string());
                            }
                        });
                        ui.end_row();
                        ui.label("Paper sides");
                        ui.horizontal(|ui| {
                            ui.selectable_value(&mut o.sides, Sides::One, "One side");
                            ui.selectable_value(&mut o.sides, Sides::ByHand, "Both sides by hand").on_hover_text("Prints the fronts, then waits while you turn the stack over");
                        });
                        ui.end_row();
                        ui.label("Size");
                        ui.add_enabled_ui(o.per_side == 1, |ui| {
                            ui.horizontal(|ui| {
                                ui.selectable_value(&mut o.actual, false, "Fit to paper");
                                ui.selectable_value(&mut o.actual, true, "Actual size");
                            })
                        });
                        ui.end_row();
                        ui.label("Quality");
                        ui.horizontal(|ui| {
                            ui.selectable_value(&mut o.fine, true, "Fine").on_hover_text("Up to 600 dpi");
                            ui.selectable_value(&mut o.fine, false, "Fast").on_hover_text("Up to 300 dpi");
                        });
                        ui.end_row();
                    });
                    match pages {
                        Err(e) => {
                            ui.colored_label(ui.visuals().error_fg_color, e);
                            ready = false;
                        }
                        Ok(v) if ready => {
                            let one = print::sides(&v, o.per_side, 1);
                            let sheets = o.copies * if o.sides == Sides::ByHand { one.len().div_ceil(2) } else { one.len() };
                            ui.label(RichText::new(format!("{} page{} on {sheets} sheet{} of paper", v.len(), s(v.len()), s(sheets))).weak());
                            let mut job = print::Job {
                                printer: o.printers[o.at].clone(),
                                settings: o.settings.clone(),
                                name: title.clone(),
                                sides: print::sides(&v, o.per_side, o.copies),
                                per_side: o.per_side,
                                actual_size: o.actual,
                                max_dpi: if o.fine { 600.0 } else { 300.0 },
                                output: None,
                            };
                            let mut backs = None;
                            if o.sides == Sides::ByHand && one.len() > 1 {
                                let (f, b) = print::by_hand(&one, o.copies, false);
                                job.sides = f;
                                backs = Some(print::Job { sides: b, ..job.clone() });
                            }
                            let ctx = ctx.clone();
                            go = Some(Box::new(move |me| me.send(&ctx, job, bytes, backs)));
                        }
                        Ok(_) => {}
                    }
                }
                Dialog::Turn(job, reverse) => {
                    ui.heading("Turn the stack over");
                    ui.label("The fronts are done. When the printer stops, put the whole stack back in the tray with the blank side ready to print, then continue.");
                    ui.checkbox(reverse, "Print the last sheet first").on_hover_text("Right for most printers that deliver pages face down");
                    ui.label(RichText::new("New to this printer? Try a 4-page print first to learn which way the stack goes.").weak());
                    verb = "Print backs";
                    let (mut job, ctx) = (job.clone(), ctx.clone());
                    if *reverse {
                        job.sides.reverse();
                    }
                    go = Some(Box::new(move |me| me.send(&ctx, job, bytes, None)));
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
                        let note = if *to == To::Word { "Keeps text, pictures, charts and tables, but not the exact layout. Tables without lines are guessed from aligned columns." } else { "Plain text only." };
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
            }
            ui.add_space(4.0);
            let mut run = false;
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let b = egui::Button::new(RichText::new(verb).color(egui::Color32::WHITE)).fill(crate::ACCENT);
                run = ui.add_enabled(ready && go.is_some(), b).clicked();
                close = ui.button("Cancel").clicked();
            });
            run
        });
        let run = r.inner;
        // A stray click must not lose the second half of a two-sided print.
        let dismissed = r.should_close() && !matches!(dialog, Dialog::Turn(..));
        if !close && !dismissed && !run {
            self.dialog = Some(dialog);
        }
        if run {
            if let Some(g) = go {
                g(self);
            }
        }
    }

    fn convert(&mut self, ctx: &egui::Context, bytes: Bytes, pages: Vec<usize>, to: To, dpi: f32) {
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
        self.start(ctx, "Converting", pages.len(), move |d, c| {
            let data = document(&bytes, &pages, to, d, c)?;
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
    for &p in pages {
        if cancel.load(Ordering::Relaxed) {
            return Err("Conversion cancelled.".into());
        }
        let page = pdf.pages().get(p).ok_or("Page not found")?;
        if to == To::Word {
            sheets.push(word::sheet(page, &cache));
        } else {
            all.push(engine::text_of(page));
        }
        done.fetch_add(1, Ordering::Relaxed);
    }
    let empty = if to == To::Word { sheets.iter().all(|s| s.scan || s.blocks.is_empty()) } else { all.iter().flatten().all(|c| c.s.trim().is_empty()) };
    if empty {
        return Err("These pages hold no text. If they are scans, run OCR first.".into());
    }
    Ok(if to == To::Word { word::docx(sheets) } else { convert::text(&all) })
}

/// The panel behind every dialog.
pub fn card(ctx: &egui::Context) -> egui::Frame {
    let theme = ctx.theme();
    egui::Frame::popup(&ctx.style_of(theme)).inner_margin(20).corner_radius(12)
}

fn s(n: usize) -> &'static str {
    if n == 1 { "" } else { "s" }
}
