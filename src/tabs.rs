//! Several PDFs in one window, each in a tab of its own, and PDFs handed over by a second start of Folio.
use crate::{ACCENT, Folio, convert, dialogs, icons, store, theme, ui::Panel};
use eframe::egui::{self, Align, Key, Layout, Modifiers, Rect, RichText, Sense, vec2};
use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;

/// What a document asks of the window it is in.
pub enum Order {
    Open(Vec<PathBuf>),
    New,
    Close,
}

struct Tab {
    id: u64,
    app: Folio,
    /// Not read yet. That happens when the tab is first looked at.
    wait: Option<PathBuf>,
    /// Made for a file. If that cannot be opened, the tab goes away again.
    fresh: bool,
    /// The tab that was in front when this one was made.
    from: u64,
    /// Its changes need not be saved.
    drop: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum Ask {
    Tab,
    Window,
}

pub(crate) struct Tabs {
    tabs: Vec<Tab>,
    front: usize,
    count: u64,
    ask: Option<Ask>,
    leaving: bool,
    /// PDFs from other starts of Folio.
    calls: Option<Receiver<Vec<PathBuf>>>,
    /// The tab strip has to be moved so that the front tab is seen.
    reveal: bool,
    ctx: egui::Context,
}

/// The document in front is what most of the window is about.
impl std::ops::Deref for Tabs {
    type Target = Folio;
    fn deref(&self) -> &Folio {
        &self.tabs[self.front].app
    }
}

impl std::ops::DerefMut for Tabs {
    fn deref_mut(&mut self) -> &mut Folio {
        &mut self.tabs[self.front].app
    }
}

fn same(a: &Path, b: &Path) -> bool {
    store::key(a) == store::key(b)
}

impl Tab {
    fn path(&self) -> Option<&PathBuf> {
        self.wait.as_ref().or(self.app.path.as_ref())
    }

    fn blank(&self) -> bool {
        self.wait.is_none() && self.app.bytes.is_none() && !self.app.held()
    }

    fn name(&self) -> String {
        match self.path().and_then(|p| p.file_name()) {
            Some(n) => n.to_string_lossy().into_owned(),
            None if self.app.bytes.is_some() => "New document".into(),
            None => "New tab".into(),
        }
    }
}

impl Tabs {
    pub fn new(ctx: &egui::Context, files: Vec<PathBuf>) -> Self {
        theme(ctx);
        let mut s = Self { tabs: vec![], front: 0, count: 0, ask: None, leaving: false, calls: None, reveal: false, ctx: ctx.clone() };
        s.add(None);
        s.open_all(files);
        s
    }

    pub fn listen(mut self, calls: Option<Receiver<Vec<PathBuf>>>) -> Self {
        self.calls = calls;
        self
    }

    fn add(&mut self, wait: Option<PathBuf>) -> usize {
        self.count += 1;
        let from = self.tabs.get(self.front).map_or(0, |t| t.id);
        self.tabs.push(Tab { id: self.count, from, app: Folio::new(&self.ctx), fresh: wait.is_some(), wait, drop: false });
        self.tabs.len() - 1
    }

    /// The empty tab in front, or a new one.
    fn blank(&mut self) -> usize {
        if self.tabs[self.front].blank() { self.front } else { self.add(None) }
    }

    /// Each PDF gets a tab. Pictures become one new PDF, and a Word file as well.
    pub fn open_all(&mut self, files: Vec<PathBuf>) {
        let alone = files.len() == 1;
        let (mut pdfs, mut pictures, mut words, mut other) = (vec![], vec![], vec![], 0);
        for f in files {
            if convert::is(&f, convert::IMAGES) {
                pictures.push(f);
            } else if convert::is(&f, convert::WORD) {
                words.push(f);
            } else if alone || convert::is(&f, &["pdf"]) {
                // A single file of an unknown kind is tried as a PDF.
                pdfs.push(f);
            } else {
                other += 1;
            }
        }
        // All pictures together make one PDF, and each Word file one of its own.
        let ctx = self.ctx.clone();
        let made = (!pictures.is_empty()).then_some(pictures).into_iter().chain(words.into_iter().take(8).map(|w| vec![w]));
        for group in made {
            let i = self.blank();
            self.tabs[i].fresh = true;
            self.show_tab(i);
            self.import(&ctx, group);
        }
        if other > 0 {
            self.msg = format!("{other} file{} of another kind {} left out.", if other == 1 { "" } else { "s" }, if other == 1 { "was" } else { "were" });
        }
        let mut to = None;
        for (n, f) in pdfs.into_iter().enumerate().take(100) {
            // The same file twice would let one tab overwrite the changes of the other.
            let i = match self.tabs.iter().position(|t| t.path().is_some_and(|p| same(p, &f))) {
                Some(i) => i,
                None if n == 0 && self.tabs[self.front].blank() => {
                    (self.tabs[self.front].wait, self.tabs[self.front].fresh) = (Some(f), true);
                    self.front
                }
                None => self.add(Some(f)),
            };
            to = to.or(Some(i));
        }
        if let Some(i) = to { self.show_tab(i); }
    }

    /// Bring a tab to the front, and read its file if that has not happened yet.
    fn show_tab(&mut self, i: usize) {
        let from = self.front;
        if i != from {
            let blank = self.tabs[from].blank() || self.tabs[i].blank();
            let [old, new] = self.tabs.get_disjoint_mut([from, i]).unwrap();
            old.app.commit_text();
            old.app.rest();
            old.app.carry(&mut new.app, !blank);
            self.front = i;
        }
        self.reveal = true;
        let t = &mut self.tabs[i];
        if let Some(p) = t.wait.take() { t.app.open(&p); }
    }

    fn close(&mut self, i: usize) {
        if i == self.front {
            if self.tabs.len() == 1 { self.add(None); }
            let next = if i + 1 < self.tabs.len() { i + 1 } else { i - 1 };
            self.show_tab(next);
        }
        self.tabs.remove(i);
        if self.front > i { self.front -= 1; }
    }

    /// Close a tab, but ask first if something would be lost.
    fn ask_close(&mut self, i: usize) {
        if self.tabs[i].app.held() { return; }
        self.tabs[i].app.commit_text();
        if self.tabs[i].app.dirty {
            self.show_tab(i);
            self.ask = Some(Ask::Tab);
        } else {
            self.close(i);
        }
    }

    /// Close the window, after a question for each tab with changes.
    fn leave(&mut self) {
        if let Some(i) = self.tabs.iter().position(|t| t.app.dirty && !t.drop) {
            self.show_tab(i);
            self.ask = Some(Ask::Window);
        } else {
            self.leaving = true;
            self.ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }

    pub fn draw(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        if let Some(f) = self.calls.as_ref().and_then(|c| c.try_recv().ok()) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            // A question on screen is answered first. The files wait behind it.
            if self.held() || self.ask.is_some() {
                for f in f { if !self.tabs.iter().any(|t| t.path().is_some_and(|p| same(p, &f))) { self.add(Some(f)); } }
            } else {
                self.open_all(f);
            }
        }
        if ctx.input(|i| i.viewport().close_requested()) && !self.leaving {
            self.commit_text();
            if let Some(i) = self.tabs.iter().position(|t| t.app.work.as_ref().is_some_and(|w| w.can_cancel())) {
                // Closing now would cut off a print or conversion halfway.
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                self.show_tab(i);
            } else if self.tabs.iter().any(|t| t.app.dirty) {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                self.tabs.iter_mut().for_each(|t| t.drop = false);
                self.leave();
            } else {
                self.keep_place(0.0, true);
            }
        }
        if !self.held() && self.ask.is_none() { self.tab_keys(&ctx); }
        let many = self.tabs.len() > 1;
        if many {
            let frame = egui::Frame::side_top_panel(ui.style()).inner_margin(egui::Margin { left: 8, right: 8, top: 5, bottom: 0 });
            egui::Panel::top("tabs").exact_size(37.0).show_separator_line(false).frame(frame).show(ui, |ui| self.strip(ui));
        }
        let (id, waiting) = (self.tabs[self.front].id, self.ask.is_some());
        (self.tabbed, self.paused) = (many, waiting);
        // What egui remembers, such as how far a page is scrolled, belongs to one tab.
        ui.push_id(("tab", id), |ui| self.tabs[self.front].app.draw(ui));
        self.question(&ctx);
        for o in std::mem::take(&mut self.orders) {
            match o {
                Order::Open(f) => self.open_all(f),
                Order::New => self.new_tab(),
                Order::Close => self.ask_close(self.front),
            }
        }
        let t = &mut self.tabs[self.front];
        if t.fresh && !t.app.held() {
            t.fresh = false;
            if t.app.bytes.is_none() && self.tabs.len() > 1 {
                let (msg, i, from) = (std::mem::take(&mut self.msg), self.front, self.tabs[self.front].from);
                if let Some(j) = self.tabs.iter().position(|t| t.id == from) { self.show_tab(j); }
                self.close(i);
                self.msg = msg;
            }
        }
    }

    fn new_tab(&mut self) {
        let i = self.blank();
        self.show_tab(i);
    }

    fn tab_keys(&mut self, ctx: &egui::Context) {
        let hit = |m, k| ctx.input_mut(|i| i.consume_key(m, k));
        let (c, cs, n) = (Modifiers::COMMAND, Modifiers::COMMAND | Modifiers::SHIFT, self.tabs.len());
        if hit(cs, Key::Tab) || hit(c, Key::PageUp) { self.show_tab((self.front + n - 1) % n); }
        if hit(c, Key::Tab) || hit(c, Key::PageDown) { self.show_tab((self.front + 1) % n); }
        if hit(c, Key::T) { self.new_tab(); }
        if hit(c, Key::W) && (n > 1 || !self.tabs[self.front].blank()) { self.ask_close(self.front); }
    }

    /// The tabs above everything else.
    fn strip(&mut self, ui: &mut egui::Ui) {
        let (mut show, mut close, mut swap, mut out, mut new) = (None, None, None, None, false);
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            new = icons::button(ui, icons::PLUS, "New tab", "Ctrl+T", false).clicked();
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                let wide = ((ui.available_width() - 4.0) / self.tabs.len() as f32 - 4.0).clamp(96.0, 210.0);
                let bar = egui::ScrollArea::horizontal().scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden).auto_shrink(false);
                bar.show(ui, |ui| ui.horizontal_centered(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    let mut places: Vec<Rect> = vec![];
                    let mut held = None;
                    for (i, t) in self.tabs.iter().enumerate() {
                        let (_, r) = ui.allocate_space(vec2(wide, 29.0));
                        // Not named after its position, which changes when it is dragged.
                        let resp = ui.interact(r, egui::Id::unique(("tab", t.id)), Sense::click_and_drag());
                        let (on, name) = (i == self.front, t.name());
                        resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, on, &name));
                        icons::note(ui, &format!("tab {}", i + 1), r);
                        let over = ui.rect_contains_pointer(r);
                        let v = ui.visuals();
                        if on || over { ui.painter().rect_filled(r, 8.0, if on { v.selection.bg_fill } else { v.widgets.hovered.weak_bg_fill }); }
                        let color = if on { v.selection.stroke.color } else { v.weak_text_color() };
                        // The cross appears where it is needed. Until then a dot tells of unsaved changes.
                        let x = Rect::from_center_size(egui::pos2(r.right() - 15.0, r.center().y), vec2(18.0, 18.0));
                        let cross = ui.interact(x, resp.id.with("close"), Sense::click());
                        if over || on && !t.app.dirty {
                            if cross.hovered() { ui.painter().rect_filled(x, 5.0, color.gamma_multiply(0.18)); }
                            icons::paint(ui.painter(), x.shrink(3.5), color, icons::CLOSE);
                        } else if t.app.dirty {
                            ui.painter().circle_filled(x.center(), 3.5, ACCENT);
                        }
                        let area = Rect::from_min_max(r.min + vec2(11.0, 0.0), egui::pos2(x.left() - 3.0, r.bottom()));
                        let mut text = egui::text::LayoutJob::simple_singleline(name, egui::FontId::proportional(13.0), color);
                        text.wrap = egui::text::TextWrapping::truncate_at_width(area.width());
                        let text = ui.painter().layout_job(text);
                        let at = egui::pos2(area.left(), area.center().y - text.size().y / 2.0);
                        ui.painter().galley(at, text, color);
                        if on && std::mem::take(&mut self.reveal) { resp.scroll_to_me(None); }
                        let resp = match t.path() { Some(p) => resp.on_hover_text(p.to_string_lossy()), None => resp };
                        if cross.clicked() || resp.middle_clicked() { close = Some(i); } else if resp.clicked() || resp.drag_started() { show = Some(i); }
                        if resp.dragged() { held = Some(i); }
                        egui::Popup::context_menu(&resp).show(|ui| {
                            if ui.button("Close").clicked() { close = Some(i); }
                            let whole = t.path().is_some() && !t.app.dirty;
                            if ui.add_enabled(whole, egui::Button::new("Move to a new window")).on_disabled_hover_text("Save it first").clicked() { out = Some(i); }
                        });
                        places.push(r);
                    }
                    // A tab that is dragged changes places with the one under the pointer.
                    if let (Some(i), Some(p)) = (held, ui.input(|i| i.pointer.latest_pos()))
                        && let Some(j) = places.iter().position(|r| p.x >= r.left() && p.x <= r.right())
                        && i != j { swap = Some((i, j)); }
                }));
            });
        });
        if let Some(i) = show { self.show_tab(i); }
        if let Some((i, j)) = swap {
            self.tabs.swap(i, j);
            if self.front == i { self.front = j; } else if self.front == j { self.front = i; }
        }
        if let Some(i) = close { self.ask_close(i); }
        // Text still being typed counts as a change that is not saved yet.
        if let Some(i) = out { self.tabs[i].app.commit_text(); }
        if let Some(i) = out.filter(|i| self.tabs[*i].app.dirty) {
            self.tabs[i].app.msg = "Save it first.".into();
        } else if let Some(i) = out && let Some(p) = self.tabs[i].path().cloned() {
            self.tabs[i].app.keep_place(0.0, true);
            self.window(Some(&p));
            let msg = std::mem::take(&mut self.msg);
            self.close(i);
            self.msg = msg;
        }
        if new { self.new_tab(); }
    }

    fn question(&mut self, ctx: &egui::Context) {
        let Some(ask) = self.ask else { return };
        let name = self.tabs[self.front].name();
        let (mut save, mut drop, mut stay) = (false, false, false);
        egui::Modal::new(egui::Id::unique("unsaved")).frame(dialogs::card(ctx)).show(ctx, |ui| {
            ui.set_max_width(360.0);
            ui.heading("Save your changes?");
            ui.add(egui::Label::new(RichText::new(name).weak()).truncate());
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                save = ui.button("Save").clicked();
                drop = ui.button("Don't save").clicked();
                stay = ui.button("Cancel").clicked() || ui.input(|i| i.key_pressed(Key::Escape));
            });
        });
        if stay { self.ask = None; }
        // If saving fails or is called off, the question stays.
        if drop || save && self.save(false) {
            self.ask = None;
            self.tabs[self.front].drop = true;
            match ask { Ask::Tab => self.close(self.front), Ask::Window => self.leave() }
        }
    }
}

impl eframe::App for Tabs {
    fn ui(&mut self, ui: &mut egui::Ui, _: &mut eframe::Frame) {
        self.draw(ui);
    }
}

impl Folio {
    /// A question or a running job covers the window.
    pub fn held(&self) -> bool {
        self.dialog.is_some() || self.work.is_some() || self.making.is_some() || self.update.is_some() || self.asking.is_some()
    }

    /// Going to the background: write down the place and keep only what is needed to come back quickly.
    fn rest(&mut self) {
        self.keep_place(0.0, true);
        let cur = self.cur;
        self.tex.retain(|k, _| k.0.abs_diff(cur) <= 1);
        self.title.clear();
    }

    /// What belongs to the window rather than to the document goes along to another tab.
    fn carry(&mut self, to: &mut Self, panel: bool) {
        (to.night, to.remember, to.colors, to.size) = (self.night, self.remember, self.colors, self.size);
        (to.sidebar, to.contents, to.panel_open) = (self.sidebar, self.contents, self.panel_open);
        (to.stamp, to.signature) = (self.stamp.clone(), self.signature.take());
        to.title.clear();
        if panel { (to.panel, to.tool) = (self.panel, self.tool); } else if to.bytes.is_none() { to.panel = Panel::All; }
    }
}

/// Handing PDFs to a window that is already open, through a named pipe of this user and this copy of Folio.
pub mod call {
    use std::fs::File;
    use std::io::{Read, Write};
    use std::os::windows::io::FromRawHandle;
    use std::path::PathBuf;
    use std::sync::mpsc::{Receiver, channel};
    use std::time::Duration;
    use windows::Win32::Foundation::ERROR_PIPE_CONNECTED;
    use windows::Win32::Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAGS_AND_ATTRIBUTES, PIPE_ACCESS_DUPLEX};
    use windows::Win32::System::Pipes::{ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_REJECT_REMOTE_CLIENTS, PIPE_UNLIMITED_INSTANCES};
    use windows::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow;
    use windows::core::HSTRING;

    /// Another copy of Folio, or another user, has another name.
    pub fn name() -> String {
        use std::hash::{Hash, Hasher};
        let mut h = std::hash::DefaultHasher::new();
        std::env::current_exe().unwrap_or_default().to_string_lossy().to_lowercase().hash(&mut h);
        for v in ["USERDOMAIN", "USERNAME"] { std::env::var_os(v).hash(&mut h); }
        format!(r"\\.\pipe\folio-{:016x}", h.finish())
    }

    /// One end of the pipe, on which a window takes PDFs.
    pub struct Ear(File);

    /// `first`: only if no window listens yet.
    pub fn ear(name: &str, first: bool) -> Option<Ear> {
        let mode = FILE_FLAGS_AND_ATTRIBUTES(PIPE_ACCESS_DUPLEX.0 | if first { FILE_FLAG_FIRST_PIPE_INSTANCE.0 } else { 0 });
        let h = unsafe { CreateNamedPipeW(&HSTRING::from(name), mode, PIPE_REJECT_REMOTE_CLIENTS, PIPE_UNLIMITED_INSTANCES, 4096, 65536, 0, None) };
        (!h.is_invalid()).then(|| Ear(unsafe { File::from_raw_handle(h.0) }))
    }

    impl Ear {
        /// Wait for PDFs for as long as Folio runs.
        pub fn listen(self, wake: impl Fn() + Send + 'static) -> Receiver<Vec<PathBuf>> {
            use std::os::windows::io::AsRawHandle;
            let (tx, rx) = channel();
            std::thread::spawn(move || {
                let mut f = self.0;
                let h = windows::Win32::Foundation::HANDLE(f.as_raw_handle());
                loop {
                    let ok = unsafe { ConnectNamedPipe(h, None) };
                    if ok.is_err_and(|e| e.code() != ERROR_PIPE_CONNECTED.to_hresult()) {
                        std::thread::sleep(Duration::from_millis(200));
                    }
                    let (mut all, mut b) = (vec![], [0u8; 4096]);
                    // A line for each file, and an empty one at the end.
                    while !all.ends_with(b"\n\n") && all.len() < 1 << 20 {
                        match f.read(&mut b) { Ok(n) if n > 0 => all.extend(&b[..n]), _ => break }
                    }
                    if all.ends_with(b"\n\n") {
                        let files: Vec<PathBuf> = String::from_utf8_lossy(&all).lines().filter(|l| !l.is_empty()).map(PathBuf::from).collect();
                        if !files.is_empty() && tx.send(files).is_ok() {
                            wake();
                            // The other side only ends once it has read this.
                            let _ = f.write_all(b"y").and_then(|_| f.sync_all());
                        }
                    }
                    unsafe { let _ = DisconnectNamedPipe(h); }
                }
            });
            rx
        }
    }

    /// Give files to an open window. False if there is none, or it does not answer.
    pub fn hand_over(name: &str, files: &[PathBuf]) -> bool {
        let Ok(mut f) = std::fs::OpenOptions::new().read(true).write(true).open(name) else { return false };
        // Windows lets a program come to the front only if the one just started agrees.
        unsafe { let _ = AllowSetForegroundWindow(u32::MAX); }
        let text: String = files.iter().map(|f| std::path::absolute(f).unwrap_or(f.clone()).to_string_lossy().into_owned() + "\n").collect();
        let mut b = [0u8];
        f.write_all((text + "\n").as_bytes()).is_ok() && f.read_exact(&mut b).is_ok() && b == *b"y"
    }

    /// Hand over the files, or become the window that others hand theirs to. Several may start at the same moment.
    pub fn answer(name: &str, files: &[PathBuf]) -> Result<Option<Ear>, ()> {
        for _ in 0..200 {
            let (tx, rx) = channel();
            let (n, f) = (name.to_string(), files.to_vec());
            std::thread::spawn(move || tx.send(hand_over(&n, &f)));
            // A window that hangs must not keep the PDF from being opened.
            match rx.recv_timeout(Duration::from_secs(3)) {
                Ok(true) => return Err(()),
                Ok(false) => {}
                Err(_) => return Ok(None),
            }
            if let Some(e) = ear(name, true) { return Ok(Some(e)); }
            std::thread::sleep(Duration::from_millis(25));
        }
        Ok(None)
    }
}
