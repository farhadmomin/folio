//! PDFs with a password: opening them, asking for the password, and putting one on when saving.
use crate::edit::{self, Res};
use crate::{ACCENT, Bytes, Folio, dialogs};
use eframe::egui::{self, Color32, Key, RichText};
use lopdf::encryption::crypt_filters::{Aes256CryptFilter, CryptFilter};
use lopdf::{Document, EncryptionState, EncryptionVersion, LoadOptions, Object, Permissions};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// How a document is protected. Folio works on the plain content and protects it again when saving.
pub struct Lock {
    state: EncryptionState,
    /// Older kinds of protection depend on the number of the file.
    id: Option<Object>,
    /// Only kept in memory, to check a saved file.
    password: String,
    /// Opened with the password that allows everything.
    pub owner: bool,
    pub allowed: Permissions,
}

pub enum Failed {
    /// No password was given, or a wrong one.
    Password,
    Other,
}

fn has(b: &[u8], what: &[u8]) -> bool {
    b.windows(what.len()).any(|w| w == what)
}

/// Whether this is the password that allows everything.
fn is_owner(state: &EncryptionState, id: &Option<Object>, password: &str) -> bool {
    let mut d = Document::with_version("2.0");
    let Ok(x) = state.encode() else { return false };
    let x = d.add_object(x);
    d.trailer.set("Encrypt", x);
    if let Some(id) = id { d.trailer.set("ID", id.clone()); }
    d.authenticate_owner_password(password).is_ok()
}

/// The plain content of a protected PDF. None if it is not protected.
pub fn open(b: &[u8], password: &str) -> Result<Option<(Vec<u8>, Lock)>, Failed> {
    if !has(b, b"/Encrypt") { return Ok(None); }
    let mut d = match Document::load_mem_with_options(b, LoadOptions::with_password(password)) {
        Ok(d) => d,
        // With an empty password a missing one is no error, so this tells the two apart.
        Err(_) => return Err(if Document::load_mem(b).is_ok_and(|d| d.is_encrypted()) { Failed::Password } else { Failed::Other }),
    };
    if d.is_encrypted() { return Err(Failed::Password); }
    let Some(state) = d.encryption_state.clone() else { return Ok(None) };
    let id = d.trailer.get(b"ID").ok().map(|o| match o {
        Object::Reference(r) => d.get_object(*r).cloned().unwrap_or(Object::Null),
        o => o.clone(),
    });
    let plain = edit::save(&mut d).map_err(|_| Failed::Other)?;
    let lock = Lock { owner: is_owner(&state, &id, password), allowed: state.permissions(), password: password.into(), state, id };
    Ok(Some((plain, lock)))
}

/// A new protection with AES-256. Without `ask`, everyone can open the file, but only do what is allowed.
pub fn new(password: &str, ask: bool, allowed: Permissions) -> Res<Lock> {
    let mut key = [0u8; 32];
    unsafe {
        use windows::Win32::Security::Cryptography::{BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom};
        BCryptGenRandom(None, &mut key, BCRYPT_USE_SYSTEM_PREFERRED_RNG).ok().map_err(|e| e.message())?;
    }
    let filter: Arc<dyn CryptFilter> = Arc::new(Aes256CryptFilter);
    let state = EncryptionState::try_from(EncryptionVersion::V5 {
        encrypt_metadata: true,
        crypt_filters: [(b"StdCF".to_vec(), filter)].into(),
        file_encryption_key: &key,
        stream_filter: b"StdCF".to_vec(),
        string_filter: b"StdCF".to_vec(),
        owner_password: password,
        user_password: if ask { password } else { "" },
        permissions: allowed,
    });
    let state = state.map_err(|_| "This password has characters that cannot be used.")?;
    Ok(Lock { state, id: None, password: password.into(), owner: true, allowed })
}

/// The document as it is written to disk.
pub fn seal(b: &[u8], lock: &Lock) -> Res<Vec<u8>> {
    let mut d = edit::load(b)?;
    let count = d.get_pages().len();
    if let Some(id) = &lock.id { d.trailer.set("ID", id.clone()); }
    if lock.state.version() == 5 { d.version = "2.0".into(); }
    d.encryption_state = None;
    d.encrypt(&lock.state).map_err(|e| e.to_string())?;
    let out = edit::save(&mut d)?;
    // Nobody could open a file that went wrong here, so another program part has to read it first.
    let seen = hayro::hayro_syntax::Pdf::new_with_password(out.clone(), &lock.password).ok().map(|p| p.pages().len());
    let same = seen == Some(count) || Document::load_mem_with_options(&out, LoadOptions::with_password(&lock.password)).is_ok_and(|d| !d.is_encrypted() && d.get_pages().len() == count);
    if same { Ok(out) } else { Err("The protected file could not be read back, so it was not saved.".into()) }
}

/// The question for a password.
pub struct Asking {
    path: PathBuf,
    /// The protected file. None if it is open already and only changing it needs the password.
    bytes: Option<Bytes>,
    text: String,
    wrong: bool,
    focus: bool,
}

/// The choices for a new protection.
#[derive(Clone, Default)]
pub struct Protect {
    pub password: String,
    pub again: String,
    /// Everyone can read it, and only changing needs the password.
    pub open: bool,
    pub print: bool,
    pub copy: bool,
    pub fill: bool,
}

impl Protect {
    pub fn ui(&mut self, ui: &mut egui::Ui, now: bool) -> Result<(), &'static str> {
        ui.heading("Protect with a password");
        egui::Grid::new("protect").num_columns(2).spacing([14.0, 8.0]).show(ui, |ui| {
            for (name, s) in [("Password", &mut self.password), ("Repeat it", &mut self.again)] {
                ui.label(name);
                ui.add(egui::TextEdit::singleline(s).password(true).desired_width(240.0));
                ui.end_row();
            }
        });
        ui.radio_value(&mut self.open, false, "Needed to open the file");
        ui.radio_value(&mut self.open, true, "Needed only to change it, and everyone can read it");
        if self.open {
            ui.indent("allowed", |ui| {
                ui.label("Without the password, still allow");
                ui.checkbox(&mut self.print, "Printing");
                ui.checkbox(&mut self.copy, "Copying text and pictures");
                ui.checkbox(&mut self.fill, "Filling in forms and adding comments");
                ui.label(RichText::new("Other programs are asked to respect this, but not all of them do. Only a password for opening really keeps people out.").weak());
            });
        }
        if now { ui.label(RichText::new("This replaces the password the file has now.").weak()); }
        ui.label(RichText::new("It is put on when you save. Folio does not keep the password: if it is lost, the file cannot be opened any more.").weak());
        match () {
            _ if self.password.is_empty() => Err(""),
            _ if self.password != self.again => Err(if self.again.is_empty() { "" } else { "The two passwords are not the same." }),
            _ => Ok(()),
        }
    }

    pub fn allowed(&self) -> Permissions {
        let mut p = Permissions::COPYABLE_FOR_ACCESSIBILITY;
        if !self.open { return Permissions::all(); }
        if self.print { p |= Permissions::PRINTABLE | Permissions::PRINTABLE_IN_HIGH_QUALITY; }
        if self.copy { p |= Permissions::COPYABLE; }
        if self.fill { p |= Permissions::FILLABLE | Permissions::ANNOTABLE; }
        p
    }
}

impl Folio {
    /// Whether the owner of the PDF allows one of these things. If not, say so.
    pub fn may(&mut self, what: Permissions, name: &str) -> bool {
        let ok = self.lock.as_ref().is_none_or(|l| l.owner || l.allowed.intersects(what));
        if !ok { self.msg = format!("The owner of this PDF does not allow {name}. With the owner's password you can: open Protect in the tools."); }
        ok
    }

    /// Show a file that was read, after asking for its password if it has one.
    pub fn unlock(&mut self, path: &Path, b: Bytes, password: Option<&str>) {
        let (plain, lock) = match open(&b, password.unwrap_or_default()) {
            Ok(Some((plain, lock))) => (Arc::new(plain), Some(lock)),
            // Without the content in the clear it may still be possible to read it.
            Ok(None) | Err(Failed::Other) => (b, None),
            Err(Failed::Password) => {
                self.asking = Some(Asking { path: path.into(), bytes: Some(b), text: String::new(), wrong: password.is_some(), focus: true });
                return;
            }
        };
        self.asking = None;
        self.opened(path, plain, lock);
    }

    pub fn ask_protect(&mut self) {
        self.commit_text();
        if self.lock.as_ref().is_some_and(|l| !l.owner) {
            let path = self.path.clone().unwrap_or_default();
            self.asking = Some(Asking { path, bytes: None, text: String::new(), wrong: false, focus: true });
        } else {
            self.dialog = Some(dialogs::Dialog::Protect(Protect { print: true, copy: true, ..Default::default() }));
        }
    }

    pub fn protect(&mut self, p: &Protect) {
        match new(&p.password, !p.open, p.allowed()) {
            Ok(l) => {
                (self.lock, self.dirty) = (Some(l), true);
                self.msg = "Save the file to put the password on it.".into();
            }
            Err(e) => self.msg = e,
        }
    }

    pub fn remove_password(&mut self) {
        if self.lock.take_if(|l| l.owner).is_some() {
            self.dirty = true;
            self.msg = "Save the file to take the password off it.".into();
        }
    }

    fn try_password(&mut self) {
        let Some(mut a) = self.asking.take() else { return };
        if let Some(b) = a.bytes.take() { return self.unlock(&a.path, b, Some(&a.text)); }
        let Some(l) = &mut self.lock else { return };
        if is_owner(&l.state, &l.id, &a.text) {
            (l.owner, l.password) = (true, a.text);
            self.msg = "You can change this PDF now.".into();
        } else {
            self.asking = Some(Asking { wrong: true, focus: true, text: String::new(), ..a });
        }
    }

    pub fn password_window(&mut self, ctx: &egui::Context) {
        let Some(a) = &mut self.asking else { return };
        let (mut go, mut close) = (false, false);
        let r = egui::Modal::new(egui::Id::unique("password")).frame(dialogs::card(ctx)).show(ctx, |ui| {
            ui.set_width(340.0);
            ui.spacing_mut().item_spacing.y = 8.0;
            ui.heading(if a.bytes.is_some() { "This PDF needs a password" } else { "Owner's password" });
            let name = a.path.file_name().unwrap_or_default().to_string_lossy();
            ui.label(RichText::new(if a.bytes.is_some() { name } else { "It allows every change to this PDF.".into() }).weak());
            let te = ui.add(egui::TextEdit::singleline(&mut a.text).password(true).hint_text("Password").desired_width(f32::INFINITY));
            if std::mem::take(&mut a.focus) { te.request_focus(); }
            if a.wrong { ui.colored_label(ui.visuals().error_fg_color, "This password is not right."); }
            go = te.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
            ui.horizontal(|ui| ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let b = egui::Button::new(RichText::new(if a.bytes.is_some() { "Open" } else { "Allow changes" }).color(Color32::WHITE)).fill(ACCENT);
                go |= ui.add(b).clicked();
                close = ui.button("Cancel").clicked();
            }));
        });
        if go { self.try_password(); } else if close || r.should_close() { self.asking = None; }
    }
}
