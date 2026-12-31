//! The window around the page: the bar on top, tools on the left, the dock below, pages and page controls on the right.
use crate::convert::To;
use crate::tabs::Order;
use crate::{ACCENT, COLORS, Folio, Tool, convert, dialog, edit, icons, store};
use lopdf::Permissions;
use eframe::egui::{self, Align, Color32, Key, Layout, Rect, RichText, Sense, Stroke, vec2};

/// What the panel on the left shows.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Panel {
    All,
    Edit,
    Comment,
    Organize,
    Sign,
    Redact,
    Convert,
    Create,
    Compare,
}

/// A few words of help below the tools of a panel.
fn note(ui: &mut egui::Ui, s: &str) {
    egui::Frame::NONE.inner_margin(egui::Margin { left: 10, right: 6, top: 8, bottom: 0 }).show(ui, |ui| ui.add(egui::Label::new(RichText::new(s).size(12.0).weak()).wrap()));
}

impl Folio {
    pub fn show_panel(&mut self, p: Panel) {
        self.commit_text();
        (self.panel, self.panel_open) = (p, true);
        self.tool = match p {
            Panel::Edit => Tool::Edit,
            Panel::Comment => Tool::Highlight,
            Panel::Redact => Tool::Redact,
            _ => Tool::Select,
        };
    }

    pub fn use_tool(&mut self, t: Tool) {
        self.commit_text();
        (self.chosen, self.outline) = (None, None);
        self.tool = t;
    }

    pub fn ask_print(&mut self) {
        self.commit_text();
        if !self.marked() && self.may(Permissions::PRINTABLE, "printing") { self.open_print(); }
    }

    fn ask_convert(&mut self, to: To) {
        self.commit_text();
        // Pages in a file of their own are not protected any more.
        let need = if to == To::Pdf { Permissions::empty() } else { Permissions::COPYABLE };
        if !self.marked() && self.may(need, "copying") { self.open_convert(to); }
    }

    fn set_night(&mut self, ctx: &egui::Context) {
        self.night = !self.night;
        ctx.set_theme(if self.night { egui::ThemePreference::Dark } else { egui::ThemePreference::System });
    }

    fn menu(&mut self, ui: &mut egui::Ui) {
        ui.set_min_width(210.0);
        let some = self.bytes.is_some();
        let item = |ui: &mut egui::Ui, on: bool, name: &str, key: &str| ui.add_enabled(on, egui::Button::new(name).shortcut_text(key)).clicked();
        if item(ui, true, "Open…", "Ctrl+O") { self.ask_open(); }
        if item(ui, true, "New tab", "Ctrl+T") { self.orders.push(Order::New); }
        if item(ui, some || self.tabbed, "Close tab", "Ctrl+W") { self.orders.push(Order::Close); }
        if item(ui, true, "Open in new window…", "Ctrl+Shift+O") { self.ask_windows(); }
        if item(ui, true, "New window", "Ctrl+N") { self.window(None); }
        ui.separator();
        if item(ui, some, "Save", "Ctrl+S") { self.commit_text(); self.save(false); }
        if item(ui, some, "Save as…", "Ctrl+Shift+S") { self.commit_text(); self.save(true); }
        if item(ui, some, "Print…", "Ctrl+P") { self.ask_print(); }
        if item(ui, some, "Protect with a password…", "") { self.ask_protect(); }
        ui.separator();
        if item(ui, some, "Turn this page right", "Ctrl+R") { self.turn_view(false, 1); }
        if item(ui, some, "Turn this page left", "Ctrl+Shift+R") { self.turn_view(false, 3); }
        if item(ui, some, "Turn all pages right", "") { self.turn_view(true, 1); }
        if item(ui, some, "Turn all pages left", "") { self.turn_view(true, 3); }
        if item(ui, true, if self.night { "Leave night mode" } else { "Night mode" }, "") { self.set_night(&ui.ctx().clone()); }
        ui.separator();
        if ui.checkbox(&mut self.remember, "Reopen where I left off").on_hover_text("Turning this off also deletes the places kept so far").changed() {
            store::set_remember(&store::folder(), self.remember);
            (self.kept, self.recent, self.recent_rx) = (None, None, None);
        }
        let mut tabs = store::tabs(&store::folder());
        if ui.checkbox(&mut tabs, "Open PDFs in tabs").on_hover_text("When off, a PDF opened from a folder gets a window of its own").changed() { store::set_tabs(&store::folder(), tabs); }
        if ui.button("Delete cache").on_hover_text("Forget where each PDF was left. Your PDFs are not touched").clicked() {
            let n = store::clear(&store::folder());
            (self.recent, self.recent_rx) = (None, None);
            // Not written again until the page is moved.
            self.msg = format!("Cache deleted: {n} remembered {}.", if n == 1 { "place" } else { "places" });
        }
        if ui.button("Check for updates…").clicked() { self.check_update(None); }
    }

    pub fn toolbar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_centered(|ui| {
            ui.spacing_mut().item_spacing.x = 3.0;
            let some = self.bytes.is_some();
            let r = icons::button(ui, icons::MENU, "Menu", "Files, windows, turning pages and updates", false);
            egui::Popup::menu(&r).show(|ui| self.menu(ui));
            ui.add_space(4.0);
            let back = ui.painter().add(egui::Shape::Noop);
            let mut area = Rect::NOTHING;
            for (name, p) in [("Tools", Panel::All), ("Edit", Panel::Edit), ("Comment", Panel::Comment), ("Organize", Panel::Organize), ("Sign", Panel::Sign), ("Convert", Panel::Convert)] {
                // What has no part of its own here belongs to Tools.
                let on = self.panel_open && (self.panel == p || p == Panel::All && matches!(self.panel, Panel::Redact | Panel::Create | Panel::Compare));
                let r = ui.add_enabled_ui(some || p == Panel::All, |ui| icons::tab(ui, name, on)).inner;
                area = area.union(r.rect);
                if r.clicked() {
                    if self.panel_open && self.panel == p { self.close_panel(); } else { self.show_panel(p); }
                }
            }
            ui.painter().set(back, egui::Shape::rect_filled(area.expand(2.0), 9.0, ui.visuals().faint_bg_color));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add_enabled_ui(some, |ui| {
                    if icons::button(ui, icons::FIND, "Find", "Ctrl+F", self.find_open).clicked() { self.find_open = !self.find_open; self.find_focus = self.find_open; }
                    if icons::button(ui, icons::PRINT, "Print", "Ctrl+P", false).clicked() { self.ask_print(); }
                    if icons::button(ui, icons::SAVE, "Save", "Ctrl+S", false).clicked() { self.commit_text(); self.save(false); }
                });
                ui.add_enabled_ui(!self.redo.is_empty(), |ui| if icons::button(ui, icons::REDO, "Redo", "Ctrl+Y", false).clicked() { self.commit_text(); self.step(false); });
                ui.add_enabled_ui(!self.undo.is_empty(), |ui| if icons::button(ui, icons::UNDO, "Undo", "Ctrl+Z", false).clicked() { self.commit_text(); self.step(true); });
                let state = [(self.lock.is_some(), "protected"), (self.dirty, "edited")].iter().filter(|s| s.0).map(|s| s.1).collect::<Vec<_>>().join(", ");
                if some && (!self.tabbed || !state.is_empty()) {
                    let n = self.path.as_ref().and_then(|p| p.file_name()).map_or("New document".into(), |n| n.to_string_lossy().into_owned());
                    ui.add_space(8.0);
                    ui.centered_and_justified(|ui| ui.add(egui::Label::new(RichText::new(if self.tabbed { state } else if state.is_empty() { n } else { format!("{n} ({state})") }).weak()).truncate()));
                }
            });
        });
    }

    fn close_panel(&mut self) {
        self.commit_text();
        self.panel_open = false;
    }

    /// The tools panel on the left: every tool, or the parts of one of them.
    pub fn side(&mut self, ui: &mut egui::Ui) {
        let some = self.bytes.is_some();
        let title = match self.panel {
            Panel::All => "Tools",
            Panel::Edit => "Edit",
            Panel::Comment => "Comment",
            Panel::Organize => "Organize pages",
            Panel::Sign => "Fill in and sign",
            Panel::Redact => "Redact",
            Panel::Convert => "Convert",
            Panel::Create => "Create a PDF",
            Panel::Compare => "Compare",
        };
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            if self.panel != Panel::All && icons::button(ui, icons::BACK, "Back to all tools", "", false).clicked() { self.show_panel(Panel::All); }
            else if self.panel == Panel::All { ui.add_space(8.0); }
            ui.label(RichText::new(title).size(16.0).strong());
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| if icons::button(ui, icons::CLOSE, "Close panel", "", false).clicked() { self.close_panel(); });
        });
        ui.add_space(4.0);
        egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            match self.panel {
                Panel::All => self.tiles(ui, some),
                Panel::Edit => {
                    self.tool_rows(ui, &[(Tool::Edit, icons::EDIT, "Edit text", "E"), (Tool::Text, icons::TEXT, "Add text", "T"), (Tool::Cover, icons::COVER, "Cover", "W")]);
                    note(ui, match self.tool {
                        Tool::Edit => "Click a line to change it, or drag it to move it.",
                        Tool::Text => "Click the page where the text should start.",
                        Tool::Cover => "Drag over an area to hide it in white. The content stays in the file. To remove it, use Redact.",
                        _ => "",
                    });
                }
                Panel::Comment => {
                    self.tool_rows(ui, &[(Tool::Highlight, icons::HIGHLIGHT, "Highlight", "H"), (Tool::Pen, icons::PEN, "Draw", "P"), (Tool::Rect, icons::BOX, "Box", "R"), (Tool::Text, icons::TEXT, "Text", "T")]);
                    self.tool_rows(ui, &[(Tool::Underline, icons::UNDERLINE, "Underline", "U"), (Tool::Strike, icons::STRIKE, "Strikethrough", "K"), (Tool::Note, icons::NOTE, "Sticky note", "N"), (Tool::Stamp, icons::STAMP, "Stamp", "S")]);
                    self.tool_rows(ui, &[(Tool::Distance, icons::RULER, "Measure distance", "M"), (Tool::Area, icons::AREA, "Measure area", "A")]);
                    if icons::row(ui, icons::SELECT, "Move or delete", "V", self.tool == Tool::Select).clicked() { self.use_tool(Tool::Select); }
                    note(ui, match self.tool {
                        Tool::Select => "Click a mark on the page. Drag it to move it, or press Delete.",
                        Tool::Note => "Click where the note should go.",
                        Tool::Stamp => "Choose the words at the bottom, then click the page.",
                        Tool::Distance => "Drag from one point to another. Set the drawing's scale at the bottom.",
                        Tool::Area => "Click each corner, then the first one again.",
                        _ => "Colors are at the bottom of the page.",
                    });
                }
                Panel::Organize => self.organize(ui),
                Panel::Compare => self.changes(ui),
                Panel::Sign => {
                    if self.signature.is_some() && icons::row(ui, icons::SIGN, "Place signature", "", false).clicked() { self.commit_text(); self.place(None); }
                    if icons::row(ui, icons::PLUS, "New signature…", "", false).clicked() { self.new_signature(); }
                    self.tool_rows(ui, &[(Tool::Select, icons::SELECT, "Fill in fields", "V"), (Tool::Text, icons::TEXT, "Add text", "T")]);
                    let fields = self.nav_ver == self.ver && !self.nav.fields.is_empty();
                    note(ui, if fields { "Green areas on the page can be filled in. Tab goes to the next one." } else { "This PDF has no fields to fill in. Use Add text to write on it." });
                    ui.add_space(8.0);
                    self.signatures(ui);
                }
                Panel::Redact => {
                    self.tool_rows(ui, &[(Tool::Redact, icons::REDACT, "Mark areas", "X")]);
                    if icons::row(ui, icons::FIND, "Find words to mark", "Ctrl+F", self.find_open).clicked() { (self.find_open, self.find_focus) = (true, true); }
                    note(ui, "Drag over what should go, then press Remove at the bottom. It is deleted from the PDF for good.");
                }
                Panel::Convert => {
                    for (to, i, n) in [(To::Word, icons::CONVERT, "To Word…"), (To::Text, icons::TEXT, "To text…"), (To::Png, icons::PICTURE, "To PNG images…"), (To::Jpeg, icons::PICTURE, "To JPEG images…"), (To::Pdf, icons::EXTRACT, "Some pages to a PDF…")] {
                        if icons::row(ui, i, n, "", false).clicked() { self.ask_convert(to); }
                    }
                }
                Panel::Create => {
                    if icons::row(ui, icons::PICTURE, "From pictures…", "", false).clicked()
                        && let Some(f) = rfd::FileDialog::new().add_filter("Pictures", convert::IMAGES).pick_files() { self.request_open(f); }
                    if icons::row(ui, icons::CREATE, "From a Word file…", "", false).clicked()
                        && let Some(f) = rfd::FileDialog::new().add_filter("Word files", convert::WORD).pick_file() { self.request_open(vec![f]); }
                    note(ui, "Word files need Microsoft Word on this computer.");
                }
            }
        });
    }

    /// Every tool, in groups of two beside each other.
    fn tiles(&mut self, ui: &mut egui::Ui, some: bool) {
        let gap = 6.0;
        let width = ((ui.available_width() - gap) / 2.0).floor();
        let mut hit = None;
        for (group, list) in [
            ("On the page", [(icons::EDIT, "Edit"), (icons::COMMENT, "Comment"), (icons::SIGN, "Sign"), (icons::REDACT, "Redact")].as_slice()),
            ("Pages", &[(icons::ORGANIZE, "Organize"), (icons::OCR, "Scan (OCR)"), (icons::HEADER, "Numbering"), (icons::WATERMARK, "Watermark")]),
            ("Files", &[(icons::OPEN, "Open"), (icons::CREATE, "Create"), (icons::CONVERT, "Convert"), (icons::PRINT, "Print"), (icons::LOCK, "Protect"), (icons::COMPARE, "Compare")]),
        ] {
            ui.add_space(6.0);
            ui.horizontal(|ui| { ui.add_space(4.0); ui.label(RichText::new(group).size(12.0).weak()); });
            ui.add_space(2.0);
            for pair in list.chunks(2) {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = gap;
                    for (icon, name) in pair {
                        let on = some || matches!(*name, "Open" | "Create");
                        if ui.add_enabled_ui(on, |ui| icons::tile(ui, icon, name, width).clicked()).inner { hit = Some(*name); }
                    }
                });
                ui.add_space(gap - ui.spacing().item_spacing.y);
            }
        }
        match hit {
            Some("Edit") => self.show_panel(Panel::Edit),
            Some("Comment") => self.show_panel(Panel::Comment),
            Some("Sign") => self.show_panel(Panel::Sign),
            Some("Redact") => self.show_panel(Panel::Redact),
            Some("Organize") => self.show_panel(Panel::Organize),
            Some("Scan (OCR)") => { self.commit_text(); self.open_ocr(); }
            Some("Numbering") => { self.commit_text(); if !self.marked() { self.open_header(); } }
            Some("Watermark") => { self.commit_text(); if !self.marked() { self.open_watermark(); } }
            Some("Open") => self.ask_open(),
            Some("Create") => self.show_panel(Panel::Create),
            Some("Convert") => self.show_panel(Panel::Convert),
            Some("Print") => self.ask_print(),
            Some("Compare") => self.show_panel(Panel::Compare),
            Some("Protect") => self.ask_protect(),
            _ => {}
        }
    }

    fn tool_rows(&mut self, ui: &mut egui::Ui, list: &[(Tool, icons::Icon, &str, &str)]) {
        for (t, i, n, k) in list {
            if icons::row(ui, i, n, k, self.tool == *t).clicked() { self.use_tool(*t); }
        }
    }

    fn new_signature(&mut self) {
        self.commit_text();
        self.making = Some(Default::default());
    }

    fn organize(&mut self, ui: &mut egui::Ui) {
        // Text still being typed is put on the page before the pages change.
        if ui.rect_contains_pointer(ui.max_rect()) && ui.input(|i| i.pointer.any_pressed()) { self.commit_text(); }
        let (n, len) = (self.cur, self.pages.len());
        ui.horizontal(|ui| { ui.add_space(10.0); ui.label(RichText::new(format!("Page {}", n + 1)).weak()); });
        if icons::row(ui, icons::TURN, "Rotate right", "", false).clicked() { self.arrange(|d| edit::rotate(d, n, 90)); }
        if icons::row(ui, icons::TURN_LEFT, "Rotate left", "", false).clicked() { self.arrange(|d| edit::rotate(d, n, -90)); }
        ui.add_enabled_ui(n > 0, |ui| if icons::row(ui, icons::UP, "Move up", "", false).clicked() { self.move_page(n, n - 1); });
        ui.add_enabled_ui(n + 1 < len, |ui| if icons::row(ui, icons::DOWN, "Move down", "", false).clicked() { self.move_page(n, n + 1); });
        ui.add_enabled_ui(len > 1, |ui| if icons::row(ui, icons::DELETE, "Delete page", "", false).clicked() { self.arrange(|d| edit::delete(d, n)); });
        if icons::row(ui, icons::CREATE, "Insert PDF after…", "", false).clicked()
            && let Some(p) = dialog().pick_file() {
            match std::fs::read(p) {
                Ok(b) => self.arrange(|d| edit::insert(d, n, &b).map(|_| ())),
                Err(e) => self.msg = e.to_string(),
            }
        }
        if icons::row(ui, icons::HEADER, "Header, footer, numbers…", "", false).clicked() { self.commit_text(); self.open_header(); }
        if icons::row(ui, icons::WATERMARK, "Watermark…", "", false).clicked() { self.commit_text(); self.open_watermark(); }
        if icons::row(ui, icons::EXTRACT, "Extract pages…", "", false).clicked() { self.ask_convert(To::Pdf); }
        note(ui, "These change the file. To turn a page only for reading, use the round arrow on the right.");
    }

    fn move_page(&mut self, from: usize, to: usize) {
        let old = self.ver;
        self.arrange(|d| edit::move_page(d, from, to));
        if self.ver != old {
            self.turns.swap(from, to);
            self.goto = Some(to);
        }
    }

    /// The tools used most, always within reach below the page.
    pub fn dock(&mut self, ctx: &egui::Context, desk: Rect) {
        let area = egui::Area::new(egui::Id::unique("dock")).pivot(egui::Align2::CENTER_BOTTOM).fixed_pos(desk.center_bottom() - vec2(0.0, 10.0));
        area.show(ctx, |ui| {
            egui::Frame::popup(ui.style()).corner_radius(12).inner_margin(4).show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 3.0;
                    if !self.back.is_empty() {
                        if icons::button(ui, icons::BACK, "Back", "Alt+Left: return to where you were", false).clicked() { self.go_back(); }
                        ui.separator();
                    }
                    for (t, i, n, k) in [
                        (Tool::Select, icons::SELECT, "Select", "V: select text, follow links, fill in fields"),
                        (Tool::Highlight, icons::HIGHLIGHT, "Highlight", "H"),
                        (Tool::Pen, icons::PEN, "Draw", "P"),
                        (Tool::Rect, icons::BOX, "Box", "R"),
                        (Tool::Text, icons::TEXT, "Add text", "T"),
                    ] {
                        if icons::button(ui, i, n, k, self.tool == t).clicked() { self.use_tool(t); }
                    }
                    let hint = if self.signature.is_some() { "Place your signature on the page" } else { "Draw a signature or use a picture of it" };
                    if icons::button(ui, icons::SIGN, "Sign", hint, self.placing.is_some()).clicked() {
                        if self.signature.is_some() { self.commit_text(); self.place(None); } else { self.new_signature(); }
                    }
                });
            });
        });
    }

    /// Pages and contents, then turning pages and zoom, at the right edge.
    pub fn rail(&mut self, ui: &mut egui::Ui) {
        ui.spacing_mut().item_spacing.y = 1.0;
        ui.add_space(6.0);
        ui.vertical_centered(|ui| {
            let (thumbs, list) = (self.sidebar && !self.contents, self.sidebar && self.contents);
            if icons::button(ui, icons::PAGES, "Pages", "Small pictures of every page", thumbs).clicked() { (self.sidebar, self.contents) = (!thumbs, false); }
            if icons::button(ui, icons::BOOKMARK, "Contents", "The bookmarks of this PDF. Ctrl+B adds one", list).clicked() { (self.sidebar, self.contents) = (!list, true); }
        });
        ui.with_layout(Layout::bottom_up(Align::Center), |ui| {
            ui.add_space(6.0);
            if icons::button(ui, icons::NIGHT, "Night mode", "", self.night).clicked() { self.set_night(&ui.ctx().clone()); }
            if icons::button(ui, icons::MINUS, "Zoom out", "Ctrl+minus", false).clicked() { self.set_zoom(self.zoom / 1.2); }
            let r = ui.add(egui::Button::new(RichText::new(format!("{:.0}%", self.zoom * 100.0)).size(11.0)).frame(false)).on_hover_text("Choose a size");
            egui::Popup::menu(&r).show(|ui| {
                if ui.selectable_label(self.fit && !self.whole, "Fit width").clicked() { self.fit_to(false); }
                if ui.selectable_label(self.fit && self.whole, "Whole page").clicked() { self.fit_to(true); }
                ui.separator();
                for z in [50, 75, 100, 125, 150, 200, 400] {
                    if ui.button(format!("{z}%")).clicked() { self.set_zoom(z as f32 / 100.0); }
                }
            });
            if icons::button(ui, icons::PLUS, "Zoom in", "Ctrl+plus", false).clicked() { self.set_zoom(self.zoom * 1.2); }
            if icons::button(ui, icons::FIT, "Fit width", "Ctrl+0. Click again for the whole page", self.fit).clicked() { self.fit_to(self.fit && !self.whole); }
            let r = icons::button(ui, icons::TURN, "Turn page", "Ctrl+R: turns this page while you read. The file is not changed.\nRight-click for the other direction and for all pages", self.turns.get(self.cur).is_some_and(|t| *t != 0));
            if r.clicked() { self.turn_view(false, 1); }
            r.context_menu(|ui| {
                if ui.button("Turn this page right").clicked() { self.turn_view(false, 1); }
                if ui.button("Turn this page left").clicked() { self.turn_view(false, 3); }
                if ui.button("Turn all pages right").clicked() { self.turn_view(true, 1); }
                if ui.button("Turn all pages left").clicked() { self.turn_view(true, 3); }
            });
            let last = self.pages.len().saturating_sub(1);
            ui.add_enabled_ui(self.cur < last, |ui| if icons::button(ui, icons::DOWN, "Next page", "Page Down", false).clicked() { self.goto = Some(self.cur + 1); });
            ui.add_enabled_ui(self.cur > 0, |ui| if icons::button(ui, icons::UP, "Previous page", "Page Up", false).clicked() { self.goto = Some(self.cur - 1); });
            ui.label(RichText::new(self.pages.len().to_string()).size(12.0).weak());
            ui.visuals_mut().text_edit_bg_color = Some(if ui.visuals().dark_mode { Color32::from_gray(44) } else { Color32::from_gray(236) });
            // Long numbers are written smaller, so that they still fit.
            let now = (self.cur + 1).to_string();
            let size = match now.len().max(self.goto_text.len()) { 0..=2 => 13.0, 3 => 11.5, 4 => 9.5, _ => 8.0 };
            let hint = RichText::new(now).size(size).color(ui.visuals().text_color());
            let r = ui.add(egui::TextEdit::singleline(&mut self.goto_text).font(egui::FontId::proportional(size)).hint_text(hint).align(egui::Align2::CENTER_CENTER).margin(egui::Margin::symmetric(2, 2)).desired_width(30.0));
            icons::note(ui, "Page number", r.rect);
            if r.on_hover_text("Type a page number and press Enter").lost_focus() {
                if let Ok(n) = self.goto_text.trim().parse::<usize>() { self.goto = Some(n.clamp(1, self.pages.len()) - 1); }
                self.goto_text.clear();
            }
        });
    }

    pub fn fit_to(&mut self, whole: bool) {
        (self.fit, self.whole, self.goto) = (true, whole, Some(self.cur));
    }

    /// Nothing is open yet.
    pub fn welcome(&mut self, ui: &mut egui::Ui) {
        ui.vertical_centered(|ui| {
            let list = self.recent.as_ref().map_or(0, |r| r.len());
            ui.add_space((ui.available_height() / 2.0 - 70.0 - list as f32 * 15.0).max(10.0));
            ui.label(RichText::new("Open a PDF to start").size(22.0));
            ui.add_space(4.0);
            ui.label(RichText::new("Or drop a PDF, picture or Word file here").weak());
            ui.add_space(14.0);
            let b = egui::Button::new(RichText::new("Open a file").size(15.0).color(Color32::WHITE)).fill(ACCENT).min_size(vec2(130.0, 36.0));
            if ui.add(b).on_hover_text("Ctrl+O").clicked() { self.ask_open(); }
            // A folder on a network that is not there can take long to answer, so the list is made beside the window.
            if self.recent.is_none() && self.recent_rx.is_none() && self.remember {
                let (tx, rx) = std::sync::mpsc::channel();
                let ctx = ui.ctx().clone();
                std::thread::spawn(move || {
                    let _ = tx.send(store::recent(&store::folder(), 8));
                    ctx.request_repaint();
                });
                self.recent_rx = Some(rx);
            }
            if let Some(r) = self.recent_rx.as_ref().and_then(|r| r.try_recv().ok()) {
                (self.recent, self.recent_rx) = (Some(r), None);
            }
            let recent = self.recent.clone().unwrap_or_default();
            if recent.is_empty() { return; }
            ui.add_space(26.0);
            ui.label(RichText::new("Read last").size(12.0).weak());
            ui.add_space(4.0);
            for p in recent {
                let name = p.file_name().unwrap_or_default().to_string_lossy().into_owned();
                let b = egui::Button::new(RichText::new(&name).size(14.0)).frame(false).truncate();
                let r = ui.add_sized([ui.available_width().min(420.0), 26.0], b);
                if r.on_hover_text(p.to_string_lossy()).clicked() { self.request_open(vec![p]); }
            }
        });
    }

    /// Messages float over the page for a while.
    pub fn toast(&mut self, ctx: &egui::Context, desk: Rect) {
        if self.msg.is_empty() { self.said.0.clear(); return; }
        let now = ctx.input(|i| i.time);
        if self.said.0 != self.msg { self.said = (self.msg.clone(), now); }
        let left = 6.0 + self.msg.len() as f64 * 0.07 - (now - self.said.1);
        if left <= 0.0 { self.msg.clear(); return; }
        ctx.request_repaint_after(std::time::Duration::from_secs_f64(left));
        let area = egui::Area::new(egui::Id::unique("toast")).order(egui::Order::Foreground).pivot(egui::Align2::CENTER_BOTTOM).fixed_pos(desk.center_bottom() - vec2(0.0, if self.pages.is_empty() { 20.0 } else { 106.0 }));
        area.show(ctx, |ui| {
            egui::Frame::NONE.fill(Color32::from_gray(38)).corner_radius(8).inner_margin(egui::Margin::symmetric(12, 7)).show(ui, |ui| {
                ui.visuals_mut().override_text_color = Some(Color32::from_gray(240));
                ui.visuals_mut().widgets.hovered.weak_bg_fill = Color32::from_gray(70);
                ui.horizontal(|ui| {
                    let wide = ui.painter().layout_no_wrap(self.msg.clone(), egui::FontId::proportional(14.0), Color32::WHITE).size().x;
                    ui.scope(|ui| {
                        ui.set_max_width(wide.min(desk.width() - 110.0).max(120.0) + 4.0);
                        ui.add(egui::Label::new(RichText::new(&self.msg).size(14.0)).wrap());
                    });
                    if icons::button(ui, icons::CLOSE, "Close message", "", false).clicked() { self.msg.clear(); }
                });
            });
        });
    }

    /// Choices of the tool in use, floating above the dock. Nothing is shown for a tool without any.
    pub fn options(&mut self, ctx: &egui::Context, desk: Rect) {
        let colors = !matches!(self.tool, Tool::Select | Tool::Cover | Tool::Edit | Tool::Redact);
        let chosen = self.tool == Tool::Select && self.chosen_note().is_some();
        if !chosen && self.placing.is_none() && self.editing.is_none() && !colors && self.tool != Tool::Redact { return; }
        let area = egui::Area::new(egui::Id::unique("tools")).pivot(egui::Align2::CENTER_BOTTOM).fixed_pos(desk.center_bottom() - vec2(0.0, 58.0));
        area.show(ctx, |ui| {
            egui::Frame::popup(ui.style()).corner_radius(12).show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    if self.placing.is_some() {
                        if ui.button(RichText::new("Place here").color(ACCENT)).on_hover_text("Enter. Drag it to move, and drag the dot to resize").clicked() { self.commit_text(); }
                        if ui.button("Cancel").clicked() { self.placing = None; }
                    } else if let Some(e) = &mut self.editing {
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
                    } else if chosen {
                        self.note_choices(ui);
                    } else if self.tool == Tool::Redact {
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
                    } else {
                        for (i, c) in COLORS.iter().enumerate() {
                            let (r, resp) = ui.allocate_exact_size(vec2(20.0, 20.0), Sense::click());
                            ui.painter().circle_filled(r.center(), 6.5, Color32::from_rgb(c[0], c[1], c[2]));
                            if self.color() == i { ui.painter().circle_stroke(r.center(), 8.5, Stroke::new(1.5, ACCENT)); }
                            if resp.clicked() { self.set_color(i); }
                        }
                        match self.tool {
                            Tool::Text => _ = ui.add(egui::DragValue::new(&mut self.size).range(6.0..=96.0).suffix(" pt")),
                            Tool::Stamp => self.stamp_choices(ui),
                            Tool::Distance | Tool::Area => self.measure_choices(ui),
                            _ => {}
                        }
                    }
                });
            });
        });
    }

    pub fn find_bar(&mut self, ui: &mut egui::Ui) {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if icons::button(ui, icons::CLOSE, "Close find", "Esc", false).clicked() { self.find_open = false; }
            let down = icons::button(ui, icons::DOWN, "Next", "Enter", false).clicked();
            let up = icons::button(ui, icons::UP, "Previous", "", false).clicked();
            let r = ui.add(egui::TextEdit::singleline(&mut self.find).hint_text("Find in document").desired_width(240.0));
            if std::mem::take(&mut self.find_focus) {
                // Typing replaces the words searched for last.
                r.request_focus();
                let mut s = egui::TextEdit::load_state(ui.ctx(), r.id).unwrap_or_default();
                s.cursor.set_char_range(Some(egui::text::CCursorRange::two(egui::text::CCursor::new(0), egui::text::CCursor::new(self.find.chars().count()))));
                s.store(ui.ctx(), r.id);
            }
            if r.changed() {
                (self.hit, self.fresh) = (0, true);
                for p in 0..self.pages.len() {
                    if !self.text.contains_key(&p) { self.request(p, crate::Kind::Text, 1.0); }
                }
                self.search();
                self.jump(0);
            }
            let enter = r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
            if enter { r.request_focus(); }
            if up || down || enter {
                self.fresh = false;
                self.jump(if up { -1 } else { 1 });
            }
            if !self.find.is_empty() {
                ui.label(if self.hits.is_empty() { "No matches".into() } else { format!("{} of {}", self.hit + 1, self.hits.len()) });
            }
        });
    }
}
