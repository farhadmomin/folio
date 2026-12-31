//! Signing with a certificate, and checking such signatures. Windows does the cryptography.
use crate::edit::{self, Res};
use crate::{Folio, forms, icons, running};
use eframe::egui::{self, Color32, RichText};
use hayro::kurbo::{Affine, Rect};
use lopdf::{Dictionary, Document, IncrementalDocument, Object, ObjectId, Stream, StringFormat, dictionary};
use std::ffi::c_void;
use std::path::PathBuf;
use windows::Win32::Foundation::SYSTEMTIME;
use windows::Win32::Security::Cryptography::*;
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::core::{HSTRING, PCWSTR, PSTR, PWSTR, w};

const CODING: CERT_QUERY_ENCODING_TYPE = CERT_QUERY_ENCODING_TYPE(X509_ASN_ENCODING.0 | PKCS_7_ASN_ENCODING.0);

struct Store(HCERTSTORE);
impl Drop for Store {
    fn drop(&mut self) {
        unsafe { let _ = CertCloseStore(Some(self.0), 0); }
    }
}

struct Cert(*const CERT_CONTEXT);
impl Drop for Cert {
    fn drop(&mut self) {
        unsafe { let _ = CertFreeCertificateContext(Some(self.0)); }
    }
}

impl Cert {
    fn name(&self, issuer: bool) -> String {
        let mut b = [0u16; 256];
        let n = unsafe { CertGetNameStringW(self.0, CERT_NAME_SIMPLE_DISPLAY_TYPE, if issuer { CERT_NAME_ISSUER_FLAG } else { 0 }, None, Some(&mut b)) };
        String::from_utf16_lossy(&b[..(n as usize).saturating_sub(1).min(255)])
    }

    /// Whether Windows knows who gave out this certificate, and whether it has run out. Nothing is asked over the internet.
    fn trusted(&self, more: Option<&Store>) -> (bool, bool) {
        unsafe {
            let para = CERT_CHAIN_PARA { cbSize: size_of::<CERT_CHAIN_PARA>() as u32, ..Default::default() };
            let mut chain = std::ptr::null_mut();
            if CertGetCertificateChain(None, self.0, None, more.map(|s| s.0), &para, CERT_CHAIN_CACHE_ONLY_URL_RETRIEVAL, None, &mut chain).is_err() || chain.is_null() { return (false, false); }
            // Running out is told apart: the day of signing is only what the signer says it was.
            let status = (*chain).TrustStatus.dwErrorStatus;
            CertFreeCertificateChain(chain);
            (status & !1 == 0, status & 1 != 0)
        }
    }
}

/// A certificate with its secret key.
pub struct Id {
    cert: Cert,
    /// Of a file, which has to stay open. Dropped last.
    _store: Option<Store>,
    pub name: String,
    pub issuer: String,
}

impl Id {
    fn new(cert: Cert, store: Option<Store>) -> Self {
        Self { name: cert.name(false), issuer: cert.name(true), cert, _store: store }
    }
}

/// The certificates of a store that have a secret key and are valid now.
fn usable(s: &Store, key: u32) -> Vec<Cert> {
    let (mut out, mut at) = (vec![], None);
    unsafe {
        loop {
            let c = CertEnumCertificatesInStore(s.0, at);
            if c.is_null() { return out; }
            at = Some(c.cast_const());
            let mut n = 0;
            let secret = key == 0 || CertGetCertificateContextProperty(c, key, None, &mut n).is_ok();
            if secret && CertVerifyTimeValidity(None, (*c).pCertInfo) == 0 { out.push(Cert(CertDuplicateCertificateContext(Some(c)))); }
        }
    }
}

/// The certificates this Windows account can sign with.
pub fn mine() -> Vec<Id> {
    let Ok(s) = (unsafe { CertOpenSystemStoreW(None, w!("MY")) }) else { return vec![] };
    usable(&Store(s), CERT_KEY_PROV_INFO_PROP_ID).into_iter().map(|c| Id::new(c, None)).collect()
}

/// Read a .pfx or .p12 file. Nothing is added to Windows.
pub fn from_file(b: &[u8], password: &str) -> Res<Id> {
    let blob = CRYPT_INTEGER_BLOB { cbData: b.len() as u32, pbData: b.as_ptr().cast_mut() };
    let s = unsafe { PFXImportCertStore(&blob, &HSTRING::from(password), CRYPT_KEY_FLAGS(PKCS12_NO_PERSIST_KEY.0 | PKCS12_ALWAYS_CNG_KSP.0)) };
    let s = Store(s.map_err(|e| if e.code().0 as u32 == 0x80070056 { "This password is not right.".to_string() } else { "This is not a certificate file.".into() })?);
    // Certificates of the authorities above it come along, but only one has the key.
    let mut c = usable(&s, CERT_NCRYPT_KEY_HANDLE_PROP_ID);
    if c.is_empty() { c = usable(&s, 5); }
    if c.is_empty() { return Err("This file has no certificate that can sign now. It may have run out.".into()); }
    Ok(Id::new(c.swap_remove(0), Some(s)))
}

/// Make a certificate of your own, as a file with a password. Valid for five years.
pub fn create(name: &str, password: &str) -> Res<Vec<u8>> {
    let e = |e: windows::core::Error| format!("The certificate could not be made: {}", e.message());
    struct Key(usize);
    impl Drop for Key {
        fn drop(&mut self) {
            unsafe { let _ = NCryptFreeObject(NCRYPT_HANDLE(self.0)); }
        }
    }
    unsafe {
        let mut p = NCRYPT_PROV_HANDLE::default();
        NCryptOpenStorageProvider(&mut p, MS_KEY_STORAGE_PROVIDER, 0).map_err(e)?;
        let _p = Key(p.0);
        let mut k = NCRYPT_KEY_HANDLE::default();
        // Without a name the key only exists in memory, until it is in the file.
        NCryptCreatePersistedKey(p, &mut k, w!("RSA"), PCWSTR::null(), CERT_KEY_SPEC(0), NCRYPT_FLAGS(0)).map_err(e)?;
        let _k = Key(k.0);
        let h = NCRYPT_HANDLE(k.0);
        NCryptSetProperty(h, NCRYPT_LENGTH_PROPERTY, &2048u32.to_le_bytes(), NCRYPT_FLAGS(0)).map_err(e)?;
        NCryptSetProperty(h, NCRYPT_EXPORT_POLICY_PROPERTY, &3u32.to_le_bytes(), NCRYPT_FLAGS(0)).map_err(e)?;
        NCryptFinalizeKey(k, NCRYPT_SILENT_FLAG).map_err(e)?;
        let who = HSTRING::from(format!("CN=\"{}\"", name.replace('"', "\"\"")));
        let mut n = 0;
        CertStrToNameW(X509_ASN_ENCODING, &who, CERT_X500_NAME_STR, None, None, &mut n, None).map_err(e)?;
        let mut subject = vec![0u8; n as usize];
        CertStrToNameW(X509_ASN_ENCODING, &who, CERT_X500_NAME_STR, None, Some(subject.as_mut_ptr()), &mut n, None).map_err(e)?;
        let subject = CRYPT_INTEGER_BLOB { cbData: n, pbData: subject.as_mut_ptr() };
        let how = CRYPT_ALGORITHM_IDENTIFIER { pszObjId: PSTR(szOID_RSA_SHA256RSA.0.cast_mut()), ..Default::default() };
        let mut until = windows::Win32::System::SystemInformation::GetSystemTime();
        (until.wYear, until.wDay) = (until.wYear + 5, until.wDay.min(28));
        // For signatures only: a bit string with digital signature and content commitment.
        let mut usage = [3u8, 2, 6, 0xC0];
        let mut ext = CERT_EXTENSION { pszObjId: PSTR(szOID_KEY_USAGE.0.cast_mut()), fCritical: true.into(), Value: CRYPT_INTEGER_BLOB { cbData: 4, pbData: usage.as_mut_ptr() } };
        let exts = CERT_EXTENSIONS { cExtension: 1, rgExtension: &mut ext };
        let c = CertCreateSelfSignCertificate(Some(HCRYPTPROV_OR_NCRYPT_KEY_HANDLE(k.0)), &subject, CERT_CREATE_SELFSIGN_NO_KEY_INFO, None, Some(&how), None, Some(&until), Some(&exts));
        if c.is_null() { return Err(e(windows::core::Error::from_thread())); }
        let c = Cert(c);
        // Windows wants the handle itself here, not a pointer to it.
        CertSetCertificateContextProperty(c.0, CERT_NCRYPT_KEY_HANDLE_PROP_ID, CERT_STORE_NO_CRYPT_RELEASE_FLAG.0, Some(k.0 as *const c_void)).map_err(e)?;
        let s = Store(CertOpenStore(CERT_STORE_PROV_MEMORY, CERT_QUERY_ENCODING_TYPE(0), None, CERT_OPEN_STORE_FLAGS(0), None).map_err(e)?);
        CertAddCertificateLinkToStore(s.0, c.0, CERT_STORE_ADD_ALWAYS, None).map_err(e)?;
        let mut alg: Vec<u16> = "AES256-SHA256\0".encode_utf16().collect();
        let strong = PKCS12_PBES2_EXPORT_PARAMS { dwSize: size_of::<PKCS12_PBES2_EXPORT_PARAMS>() as u32, pwszPbes2Alg: PWSTR(alg.as_mut_ptr()), ..Default::default() };
        let (flags, password) = (EXPORT_PRIVATE_KEYS | REPORT_NO_PRIVATE_KEY | REPORT_NOT_ABLE_TO_EXPORT_PRIVATE_KEY | PKCS12_EXPORT_PBES2_PARAMS, HSTRING::from(password));
        let para: *const c_void = (&raw const strong).cast();
        let mut out = CRYPT_INTEGER_BLOB::default();
        PFXExportCertStoreEx(s.0, &mut out, &password, para, flags).map_err(e)?;
        let mut data = vec![0u8; out.cbData as usize];
        out.pbData = data.as_mut_ptr();
        PFXExportCertStoreEx(s.0, &mut out, &password, para, flags).map_err(e)?;
        data.truncate(out.cbData as usize);
        Ok(data)
    }
}

/// Sign these pieces, read as one. Without `real`, only the most room a signature can need is found out.
fn seal(id: &Id, parts: [&[u8]; 2], real: bool) -> Res<Vec<u8>> {
    let mut with = [id.cert.0.cast_mut()];
    let para = CRYPT_SIGN_MESSAGE_PARA {
        cbSize: size_of::<CRYPT_SIGN_MESSAGE_PARA>() as u32,
        dwMsgEncodingType: CODING.0,
        pSigningCert: id.cert.0,
        HashAlgorithm: CRYPT_ALGORITHM_IDENTIFIER { pszObjId: PSTR(szOID_NIST_sha256.0.cast_mut()), ..Default::default() },
        cMsgCert: 1,
        rgpMsgCert: with.as_mut_ptr(),
        ..Default::default()
    };
    let (at, len) = (parts.map(|p| p.as_ptr()), parts.map(|p| p.len() as u32));
    let e = |e: windows::core::Error| format!("Windows could not sign with this certificate: {}", e.message());
    unsafe {
        let mut n = 0;
        CryptSignMessage(&para, true, 2, Some(at.as_ptr()), len.as_ptr(), None, &mut n).map_err(e)?;
        let mut out = vec![0u8; n as usize];
        if real {
            CryptSignMessage(&para, true, 2, Some(at.as_ptr()), len.as_ptr(), Some(out.as_mut_ptr()), &mut n).map_err(e)?;
            out.truncate(n as usize);
        }
        Ok(out)
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Spot {
    Hidden,
    /// Right and bottom, or the opposite.
    Corner(bool, bool),
    /// An empty field for a signature.
    Field(usize, ObjectId),
}

pub struct Look<'a> {
    pub page: usize,
    pub spot: Spot,
    pub reason: String,
    pub place: String,
    pub picture: Option<&'a image::RgbaImage>,
}

/// The date the way PDFs write it, with the difference to world time.
fn stamp() -> String {
    let t = unsafe { GetLocalTime() };
    let u = unsafe { windows::Win32::System::SystemInformation::GetSystemTime() };
    let min = |t: &SYSTEMTIME| t.wDay as i64 * 1440 + t.wHour as i64 * 60 + t.wMinute as i64;
    let mut off = min(&t) - min(&u);
    // Over the end of a month, the days are far apart.
    if off > 1440 { off = -(1440 - (off % 1440)); } else if off < -1440 { off = (off % 1440) + 1440; }
    format!("D:{:04}{:02}{:02}{:02}{:02}{:02}{}{:02}'{:02}'", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond, if off < 0 { '-' } else { '+' }, off.abs() / 60, off.abs() % 60)
}

fn find(b: &[u8], what: &[u8]) -> Option<usize> {
    b.windows(what.len()).position(|w| w == what)
}

/// Sign the document. The old file stays as it is inside the new one, so earlier signatures stay valid.
pub fn sign(bytes: &[u8], info: &[([f32; 2], Affine)], id: &Id, look: &Look) -> Res<Vec<u8>> {
    let e = |e: lopdf::Error| e.to_string();
    let mut old = edit::load(bytes)?;
    let mut base = bytes.to_vec();
    if signed(&old, bytes).is_empty() {
        // A fresh copy has no odd parts that adding to it could trip over.
        base = edit::save(&mut old)?;
        old = edit::load(&base)?;
    }
    let page = match look.spot { Spot::Field(p, _) => p, _ => look.page };
    let page_id = edit::page(&old, page)?;
    let (size, tf) = info[page];
    let count = signed(&old, &base).len();
    let cat_id = old.trailer.get(b"Root").and_then(|o| o.as_reference()).map_err(e)?;
    let mut form = old.get_dictionary(cat_id).map_err(e)?.get(b"AcroForm").ok().cloned().unwrap_or_else(|| Object::Dictionary(Dictionary::new()));
    let mut annots = old.get_dictionary(page_id).map_err(e)?.get(b"Annots").ok().cloned().unwrap_or_else(|| Object::Array(vec![]));
    let mut names = vec![];
    for x in old.objects.values().filter_map(|o| o.as_dict().ok()) {
        if let Some(t) = x.get(b"T").ok().and_then(|t| t.as_str().ok()) { names.push(t.to_vec()); }
    }
    let field = match look.spot { Spot::Field(_, f) => Some((f, old.get_dictionary(f).map_err(e)?.clone())), _ => None };

    let mut inc = IncrementalDocument::create_from(base, old);
    let room = seal(id, [b"", b""], false)?.len() + 256;
    let wide = 9_999_999_999i64;
    let mut sig = dictionary! {
        "Type" => "Sig", "Filter" => "Adobe.PPKLite", "SubFilter" => "adbe.pkcs7.detached",
        "ByteRange" => vec![0.into(), wide.into(), wide.into(), wide.into()],
        "Contents" => Object::String(vec![0; room], StringFormat::Hexadecimal),
        "M" => Object::string_literal(stamp()), "Name" => lopdf::text_string(&id.name),
    };
    for (k, v) in [("Reason", &look.reason), ("Location", &look.place)] {
        if !v.trim().is_empty() { sig.set(k, lopdf::text_string(v.trim())); }
    }
    let sig = inc.new_document.add_object(sig);
    // Where it is seen, in page points.
    let r = match (&field, look.spot) {
        (Some((_, x)), _) => {
            let v: Vec<f32> = x.get(b"Rect").and_then(|r| r.as_array()).map_err(e)?.iter().filter_map(|o| o.as_float().ok()).collect();
            let &[a, b, c, d] = &v[..] else { return Err("This field has no place on the page.".into()) };
            crate::links::on_screen([a.min(c), b.min(d), a.max(c), b.max(d)], tf)
        }
        (_, Spot::Corner(right, bottom)) => {
            let (w, h) = (210.0f32.min(size[0] - 20.0), 62.0f32.min(size[1] - 20.0));
            // A second signature goes beside the first one.
            let up = count as f32 * (h + 8.0) % (size[1] - h - 60.0).max(1.0);
            let x = if right { size[0] - w - 30.0 } else { 30.0 }.max(10.0);
            let y = if bottom { size[1] - h - 30.0 - up } else { 30.0 + up }.clamp(10.0, size[1] - h);
            [x, y, x + w, y + h]
        }
        _ => [0.0; 4],
    };
    let mut widget = field.as_ref().map(|f| f.1.clone()).unwrap_or_else(|| {
        let name = (1..).map(|n| format!("Signature{n}")).find(|n| !names.iter().any(|m| m == n.as_bytes())).unwrap();
        dictionary! { "Type" => "Annot", "Subtype" => "Widget", "FT" => "Sig", "T" => Object::string_literal(name), "P" => page_id }
    });
    // Printed, and not to be moved.
    widget.set("F", 132);
    if r[2] > r[0] {
        let b = tf.inverse().transform_rect_bbox(Rect::new(r[0] as f64, r[1] as f64, r[2] as f64, r[3] as f64));
        let area: Vec<Object> = [b.x0, b.y0, b.x1, b.y1].map(|v| Object::from(v as f32)).to_vec();
        let d = &mut inc.new_document;
        let mut res = dictionary! { "Font" => dictionary! { "F" => edit::helvetica(""), "B" => edit::helvetica("-Bold") } };
        let mut c = vec![];
        let mut x = r[0] + 6.0;
        if let Some(i) = look.picture {
            let pic = forms::picture(d, i);
            res.set("XObject", dictionary! { "P" => pic });
            let (w, h) = ((r[2] - r[0]) * 0.42, r[3] - r[1] - 8.0);
            let k = (w / i.width() as f32).min(h / i.height() as f32);
            let (w1, h1) = (i.width() as f32 * k, i.height() as f32 * k);
            let (px, py) = (x + (w - w1) / 2.0, r[1] + 4.0 + (h - h1) / 2.0);
            let inv = tf.inverse();
            let pt = |x: f32, y: f32| inv * hayro::kurbo::Point::new(x as f64, y as f64);
            let (o, a, b) = (pt(px, py + h1), pt(px + w1, py + h1), pt(px, py));
            c.extend(format!("q {:.4} {:.4} {:.4} {:.4} {:.4} {:.4} cm /P Do Q\n", a.x - o.x, a.y - o.y, b.x - o.x, b.y - o.y, o.x, o.y).bytes());
            x += w + 8.0;
        }
        let latin = |s: &str| s.chars().all(|c| edit::ansi(c).is_some());
        let mut lines = vec![("F", "Digitally signed by".to_string())];
        // The name is always in the certificate, even if these letters cannot be drawn.
        if latin(&id.name) { lines.push(("B", id.name.clone())); } else { lines[0].1 = "Digitally signed".into(); }
        lines.push(("F", crate::today()));
        for s in [&look.reason, &look.place] {
            if !s.trim().is_empty() && latin(s) { lines.push(("F", s.trim().into())); }
        }
        let step = ((r[3] - r[1] - 6.0) / lines.len() as f32).min(13.0);
        c.extend(b"0.1 0.1 0.13 rg\n");
        let top = r[1] + (r[3] - r[1] - step * lines.len() as f32) / 2.0;
        for (i, (font, s)) in lines.iter().enumerate() {
            let mut size = step * if *font == "B" { 0.84 } else { 0.7 };
            let long = crate::engine::width(s) as f32 * size * 1.07;
            size *= ((r[2] - x - 5.0) / long).min(1.0);
            let mut t = running::words(tf, [x, top + step * (i as f32 + 0.78)], 0.0, size, s);
            if *font == "B" { t[4] = b'B'; }
            c.extend(t);
        }
        let mut f = Stream::new(dictionary! { "Type" => "XObject", "Subtype" => "Form", "BBox" => area.clone(), "Resources" => res }, c);
        let _ = f.compress();
        let ap = d.add_object(f);
        widget.set("AP", dictionary! { "N" => ap });
        widget.set("Rect", area);
    } else {
        widget.set("Rect", vec![0.into(), 0.into(), 0.into(), 0.into()]);
    }
    // The value belongs to the field, which may be the parent of the box.
    let above = widget.get(b"Parent").and_then(|p| p.as_reference()).ok().filter(|_| field.is_some() && !widget.has(b"T"));
    match above {
        Some(p) => {
            inc.opt_clone_object_to_new_document(p).map_err(e)?;
            inc.new_document.get_dictionary_mut(p).map_err(e)?.set("V", sig);
        }
        None => widget.set("V", sig),
    }
    match &field {
        Some((f, _)) => inc.new_document.set_object(*f, widget),
        None => {
            let new = inc.new_document.add_object(widget);
            // Lists may be objects of their own or parts of the page and the catalog.
            let mut own = |o: &mut Object, f: &mut dyn FnMut(&mut Object)| -> Res<bool> {
                if let Object::Reference(r) = o {
                    let r = *r;
                    if inc.opt_clone_object_to_new_document(r).is_ok() {
                        f(inc.new_document.get_object_mut(r).map_err(|e| e.to_string())?);
                        return Ok(false);
                    }
                }
                f(o);
                Ok(true)
            };
            let direct = own(&mut annots, &mut |o| if let Object::Array(a) = o { a.push(new.into()) } else { *o = Object::Array(vec![new.into()]) })?;
            let mut fields = match &form {
                Object::Reference(r) => inc.get_prev_documents().get_dictionary(*r).ok().and_then(|x| x.get(b"Fields").ok().cloned()),
                Object::Dictionary(x) => x.get(b"Fields").ok().cloned(),
                _ => None,
            }.unwrap_or_else(|| Object::Array(vec![]));
            let mut own = |o: &mut Object, f: &mut dyn FnMut(&mut Object)| -> Res<()> {
                if let Object::Reference(r) = o {
                    let r = *r;
                    if inc.opt_clone_object_to_new_document(r).is_ok() {
                        f(inc.new_document.get_object_mut(r).map_err(|e| e.to_string())?);
                        return Ok(());
                    }
                }
                f(o);
                Ok(())
            };
            own(&mut fields, &mut |o| if let Object::Array(a) = o { a.push(new.into()) } else { *o = Object::Array(vec![new.into()]) })?;
            own(&mut form, &mut |o| {
                if !matches!(o, Object::Dictionary(_)) { *o = Object::Dictionary(Dictionary::new()); }
                if let Object::Dictionary(x) = o { x.set("Fields", fields.clone()); }
            })?;
            if direct {
                inc.opt_clone_object_to_new_document(page_id).map_err(e)?;
                inc.new_document.get_dictionary_mut(page_id).map_err(e)?.set("Annots", annots);
            }
        }
    }
    // Tells other programs that signatures are here and that only adding to the file keeps them valid.
    match &mut form {
        Object::Reference(r) => {
            inc.opt_clone_object_to_new_document(*r).map_err(e)?;
            inc.new_document.get_dictionary_mut(*r).map_err(e)?.set("SigFlags", 3);
        }
        Object::Dictionary(x) => {
            x.set("SigFlags", 3);
            inc.opt_clone_object_to_new_document(cat_id).map_err(e)?;
            inc.new_document.get_dictionary_mut(cat_id).map_err(e)?.set("AcroForm", form);
        }
        _ => {}
    }
    let start = inc.get_prev_documents_bytes().len();
    let mut out = vec![];
    inc.save_to(&mut out).map_err(|e| e.to_string())?;

    // Now the places are known: everything but the signature itself is signed.
    let lost = || "The signature could not be placed in the file.".to_string();
    let zeros = [b"<".as_slice(), &vec![b'0'; room * 2], b">"].concat();
    let from = start + find(&out[start..], &zeros).ok_or_else(lost)?;
    let to = from + zeros.len();
    let marks = format!("[0 {wide} {wide} {wide}]").into_bytes();
    let at = start + find(&out[start..], &marks).ok_or_else(lost)?;
    let mut range = format!("[0 {from} {to} {}", out.len() - to).into_bytes();
    range.resize(marks.len() - 1, b' ');
    range.push(b']');
    out[at..at + marks.len()].copy_from_slice(&range);
    let s = seal(id, [&out[..from], &out[to..]], true)?;
    if s.len() > room { return Err(lost()); }
    let hex: Vec<u8> = s.iter().flat_map(|b| format!("{b:02x}").into_bytes()).collect();
    out[from + 1..from + 1 + hex.len()].copy_from_slice(&hex);
    // Read it back before anyone relies on it.
    let good = signed(&edit::load(&out)?, &out);
    if good.len() != count + 1 || !good.iter().any(|s| s.state == State::Good && s.whole) { return Err("The signature could not be read back, so nothing was changed.".into()); }
    Ok(out)
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum State {
    Good,
    /// The signed part is not what it was.
    Broken,
    /// Of a kind Folio cannot check.
    Other,
}

#[derive(Clone, Debug)]
pub struct Signed {
    pub state: State,
    /// It covers the whole file, so nothing was added later.
    pub whole: bool,
    /// Windows knows who gave out the certificate.
    pub trusted: bool,
    /// The certificate is not valid today.
    pub expired: bool,
    pub name: String,
    pub issuer: String,
    pub when: String,
    pub reason: String,
}

/// The length of the signature itself, without the zeros that fill its room.
fn length(b: &[u8]) -> usize {
    let n = match b {
        [0x30, n, ..] if *n < 128 => *n as usize + 2,
        [0x30, n, rest @ ..] if (1..=4).contains(&(n & 127)) && rest.len() >= (n & 127) as usize => rest[..(n & 127) as usize].iter().fold(0, |a, b| a << 8 | *b as usize) + 2 + (n & 127) as usize,
        _ => b.len(),
    };
    n.min(b.len())
}

fn check(x: &Dictionary, d: &Document, bytes: &[u8]) -> Option<Signed> {
    let get = |k: &[u8]| x.get(k).ok().map(|o| match o { Object::Reference(r) => d.get_object(*r).unwrap_or(&Object::Null), o => o });
    let text = |k: &[u8]| get(k).and_then(|o| lopdf::decode_text_string(o).ok()).unwrap_or_default();
    let range: Vec<usize> = get(b"ByteRange")?.as_array().ok()?.iter().filter_map(|n| usize::try_from(n.as_i64().ok()?).ok()).collect();
    let data = get(b"Contents")?.as_str().ok()?;
    let when = text(b"M");
    let n: Vec<char> = when.trim_start_matches("D:").chars().collect();
    let part = |a: usize, b: usize| n.get(a..b).map(|c| c.iter().collect::<String>()).unwrap_or_default();
    let when = if n.len() >= 12 { format!("{}-{}-{} {}:{}", part(0, 4), part(4, 6), part(6, 8), part(8, 10), part(10, 12)) } else { String::new() };
    let mut s = Signed { state: State::Broken, whole: false, trusted: false, expired: false, name: text(b"Name"), issuer: String::new(), when, reason: text(b"Reason") };
    let kind = get(b"SubFilter").and_then(|k| k.as_name().ok()).unwrap_or_default();
    if !matches!(kind, b"adbe.pkcs7.detached" | b"ETSI.CAdES.detached") {
        s.state = State::Other;
        return Some(s);
    }
    let &[a, b, c, e] = &range[..] else { return Some(s) };
    let end = c.checked_add(e)?;
    // The only part left out has to be the signature, or anything could hide there.
    let hole = bytes.get(b..c).unwrap_or_default();
    let hex: Vec<u8> = hole.iter().copied().filter(|c| c.is_ascii_hexdigit()).collect();
    let clean = hole.iter().skip(1).take(hole.len().saturating_sub(2)).all(|c| c.is_ascii_hexdigit() || c.is_ascii_whitespace());
    let same = clean && hole.first() == Some(&b'<') && hole.last() == Some(&b'>') && hex.len().div_ceil(2) == data.len() && hex.chunks(2).zip(data).all(|(h, d)| u8::from_str_radix(std::str::from_utf8(h).unwrap(), 16).is_ok_and(|v| if h.len() == 2 { v == *d } else { v << 4 == *d }));
    if a != 0 || end > bytes.len() || !same { return Some(s); }
    s.whole = bytes[end..].iter().all(|b| b.is_ascii_whitespace());
    let msg = &data[..length(data)];
    unsafe {
        let para = CRYPT_VERIFY_MESSAGE_PARA { cbSize: size_of::<CRYPT_VERIFY_MESSAGE_PARA>() as u32, dwMsgAndCertEncodingType: CODING.0, ..Default::default() };
        let (at, len) = ([bytes.as_ptr(), bytes[c..].as_ptr()], [b as u32, e as u32]);
        let mut who = std::ptr::null_mut();
        if CryptVerifyDetachedMessageSignature(&para, 0, msg, 2, at.as_ptr(), len.as_ptr(), Some(&mut who)).is_ok() { s.state = State::Good; }
        if !who.is_null() {
            let who = Cert(who);
            let with = CryptGetMessageCertificates(CODING.0, None, 0, msg).ok().map(Store);
            (s.trusted, s.expired) = who.trusted(with.as_ref());
            (s.name, s.issuer) = (who.name(false), who.name(true));
        }
    }
    Some(s)
}

/// Every signature in a file, checked against its bytes.
pub fn signed(d: &Document, bytes: &[u8]) -> Vec<Signed> {
    let mut out: Vec<(usize, Signed)> = vec![];
    for o in d.objects.values() {
        let Ok(x) = o.as_dict() else { continue };
        // The signature is an object of its own, or part of its field.
        let x = if x.has(b"ByteRange") { x } else if let Ok(v) = x.get(b"V").and_then(|v| v.as_dict()) && v.has(b"ByteRange") { v } else { continue };
        let end = x.get(b"ByteRange").and_then(|r| r.as_array()).ok().and_then(|r| r.get(2)?.as_i64().ok()).unwrap_or(0);
        if let Some(s) = check(x, d, bytes) { out.push((end as usize, s)); }
    }
    out.sort_by_key(|s| s.0);
    out.into_iter().map(|s| s.1).collect()
}

impl Signed {
    /// What to say about it. `last` is true for the newest one.
    pub fn about(&self, last: bool) -> (Color32, String) {
        let (green, orange, red) = (Color32::from_rgb(30, 160, 90), Color32::from_rgb(222, 146, 20), Color32::from_rgb(220, 60, 60));
        match self.state {
            State::Broken => (red, "Not valid: the PDF was changed after it was signed.".into()),
            State::Other => (orange, "Folio cannot check this kind of signature.".into()),
            State::Good if last && !self.whole => (orange, "What was signed is unchanged, but something was added to the PDF later.".into()),
            State::Good => {
                // Between two signatures anything can be added, and only the later one covers it.
                let what = if self.whole { "Unchanged since signing." } else { "What was signed is unchanged. The PDF was added to before the next signature, so check that this is what you expect." };
                if self.trusted && self.expired && !self.issuer.is_empty() { (orange, format!("{what} Confirmed by {}, but the certificate is no longer valid today, and Folio cannot prove it was valid on the day of signing.", self.issuer)) }
                else if self.trusted && !self.issuer.is_empty() { (if self.whole { green } else { orange }, format!("{what} Confirmed by {}.", self.issuer)) }
                else { (orange, format!("{what} Windows does not know “{}”, so who signed is not confirmed.", self.issuer)) }
            }
        }
    }
}

/// The choices for signing.
pub struct Certify {
    pub ids: Vec<Id>,
    pub at: usize,
    pub spot: Spot,
    pub reason: String,
    pub place: String,
    pub drawn: bool,
    /// A file waiting for its password.
    pub file: Option<(PathBuf, String)>,
    /// Name, password and the password again for a new certificate.
    pub new: Option<[String; 3]>,
    pub error: String,
}

impl Certify {
    pub fn add_file(&mut self) {
        let Some((p, word)) = &self.file else { return };
        match std::fs::read(p).map_err(|e| e.to_string()).and_then(|b| from_file(&b, word)) {
            Ok(id) => {
                self.ids.insert(0, id);
                (self.at, self.file) = (0, None);
                self.error.clear();
            }
            Err(e) => self.error = e,
        }
    }

    fn make(&mut self) {
        let Some([name, word, _]) = &self.new else { return };
        let Some(p) = rfd::FileDialog::new().add_filter("Certificate", &["pfx"]).set_file_name(format!("{}.pfx", name.trim())).save_file() else { return };
        match create(name.trim(), word).and_then(|b| std::fs::write(&p, b).map_err(|e| e.to_string())) {
            Ok(()) => {
                (self.file, self.new) = (Some((p, word.clone())), None);
                self.add_file();
            }
            Err(e) => self.error = e,
        }
    }
}

impl Folio {
    pub fn ask_certify(&mut self) {
        self.commit_text();
        if self.marked() { return; }
        if self.lock.is_some() {
            self.msg = "A PDF with a password cannot be signed here. Take the password off first.".into();
            return;
        }
        let field = self.empty_field();
        self.dialog = Some(crate::dialogs::Dialog::Certify(Box::new(Certify {
            ids: mine(),
            at: 0,
            spot: field.map_or(Spot::Corner(true, true), |f| Spot::Field(f.0, f.1)),
            reason: String::new(),
            place: String::new(),
            drawn: self.signature.is_some(),
            file: None,
            new: None,
            error: String::new(),
        })));
    }

    /// The first field for a signature that is still empty.
    fn empty_field(&self) -> Option<(usize, ObjectId)> {
        if self.nav_ver != self.ver { return None; }
        let list = self.nav.fields.iter().flat_map(|(p, l)| l.iter().filter(|f| f.kind == forms::Kind::Sign).map(|f| (*p, f.id)));
        list.min()
    }

    /// True if everything needed is there.
    pub fn certify_ui(&mut self, ui: &mut egui::Ui, c: &mut Certify) -> bool {
        ui.heading("Sign with a certificate");
        ui.label(RichText::new("Shows who signed, and that nothing was changed since.").weak());
        if c.new.is_some() { return self.new_certificate(ui, c); }
        egui::Grid::new("certify").num_columns(2).spacing([14.0, 8.0]).show(ui, |ui| {
            ui.label("Certificate");
            ui.vertical(|ui| {
                if c.ids.is_empty() {
                    ui.label(RichText::new("None in Windows yet").weak());
                } else {
                    let name = |i: &Id| if i.name == i.issuer { format!("{} (made by yourself)", i.name) } else { format!("{} (from {})", i.name, i.issuer) };
                    egui::ComboBox::from_id_salt("certificate").width(280.0).truncate().selected_text(name(&c.ids[c.at])).show_ui(ui, |ui| {
                        for (n, i) in c.ids.iter().enumerate() { ui.selectable_value(&mut c.at, n, name(i)); }
                    });
                }
                ui.horizontal(|ui| {
                    if ui.button("From a file…").on_hover_text("A .pfx or .p12 file. It is only used here, and not added to Windows").clicked()
                        && let Some(p) = rfd::FileDialog::new().add_filter("Certificate", &["pfx", "p12"]).pick_file() { c.file = Some((p, String::new())); }
                    if ui.button("Make one…").on_hover_text("A certificate in your own name, kept in a file").clicked() { c.new = Some(Default::default()); }
                });
                let mut use_it = false;
                if let Some((p, word)) = &mut c.file {
                    ui.label(RichText::new(p.file_name().unwrap_or_default().to_string_lossy()).weak());
                    ui.horizontal(|ui| {
                        let te = ui.add(egui::TextEdit::singleline(word).password(true).hint_text("Its password").desired_width(170.0));
                        use_it = ui.button("Use").clicked() || te.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    });
                }
                if use_it { c.add_file(); }
                if !c.error.is_empty() { ui.colored_label(ui.visuals().error_fg_color, &c.error); }
            });
            ui.end_row();
            ui.label("Reason");
            ui.add(egui::TextEdit::singleline(&mut c.reason).hint_text("Can stay empty").desired_width(280.0));
            ui.end_row();
            ui.label("Place");
            ui.add(egui::TextEdit::singleline(&mut c.place).hint_text("Can stay empty").desired_width(280.0));
            ui.end_row();
            ui.label("Shown");
            let field = self.empty_field().map(|f| Spot::Field(f.0, f.1));
            let name = |s: Spot, here: usize| match s {
                Spot::Hidden => "Not on the page".to_string(),
                Spot::Field(p, _) => format!("In the field on page {}", p + 1),
                Spot::Corner(r, b) => format!("Page {}, {} {}", here + 1, if b { "bottom" } else { "top" }, if r { "right" } else { "left" }),
            };
            let here = self.cur;
            egui::ComboBox::from_id_salt("shown").width(280.0).selected_text(name(c.spot, here)).show_ui(ui, |ui| {
                for s in field.into_iter().chain([Spot::Corner(true, true), Spot::Corner(false, true), Spot::Corner(true, false), Spot::Corner(false, false), Spot::Hidden]) { ui.selectable_value(&mut c.spot, s, name(s, here)); }
            });
            ui.end_row();
        });
        if self.signature.is_some() && c.spot != Spot::Hidden { ui.checkbox(&mut c.drawn, "With my drawn signature"); }
        ui.label(RichText::new("Sign last: any change after this makes the signature invalid.").weak());
        !c.ids.is_empty()
    }

    fn new_certificate(&mut self, ui: &mut egui::Ui, c: &mut Certify) -> bool {
        let Some(n) = &mut c.new else { return false };
        egui::Grid::new("new certificate").num_columns(2).spacing([14.0, 8.0]).show(ui, |ui| {
            for (i, l) in ["Your name", "Password", "Repeat it"].into_iter().enumerate() {
                ui.label(l);
                ui.add(egui::TextEdit::singleline(&mut n[i]).password(i > 0).char_limit(if i == 0 { 60 } else { 120 }).desired_width(260.0));
                ui.end_row();
            }
        });
        ui.label(RichText::new("Others see that the PDF is unchanged, but their computers cannot confirm who you are. For contracts, get a certificate from an authority. Keep the file and its password: whoever has both can sign as you.").weak());
        if !c.error.is_empty() { ui.colored_label(ui.visuals().error_fg_color, &c.error); }
        let ready = !n[0].trim().is_empty() && !n[1].is_empty() && n[1] == n[2];
        if !n[2].is_empty() && n[1] != n[2] { ui.colored_label(ui.visuals().error_fg_color, "The two passwords are not the same."); }
        let (mut make, mut back) = (false, false);
        ui.horizontal(|ui| {
            make = ui.add_enabled(ready, egui::Button::new("Make and save…")).clicked();
            back = ui.button("Back").clicked();
        });
        if make { c.make(); }
        if back { c.new = None; }
        false
    }

    pub fn certify(&mut self, c: &Certify) {
        let (Some(old), Some(id)) = (self.bytes.clone(), c.ids.get(c.at)) else { return };
        let picture = self.signature.as_ref().map(|s| &s.1).filter(|_| c.drawn);
        let look = Look { page: self.cur, spot: c.spot, reason: c.reason.clone(), place: c.place.clone(), picture };
        let new = sign(&old, &self.pages, id, &look);
        let ver = self.ver;
        // What this breaks is nothing, so no warning is due.
        self.nav.signed.clear();
        self.accept(old, new);
        if self.ver != ver { self.msg = format!("Signed as {}. Save the file now, and change nothing after that.", id.name); }
    }

    /// The signatures of the PDF and what they are worth.
    pub fn signatures(&mut self, ui: &mut egui::Ui) {
        if icons::row(ui, icons::CERTIFY, "Sign with a certificate…", "", false).clicked() { self.ask_certify(); }
        if self.nav.signed.is_empty() || self.nav_ver != self.ver { return; }
        ui.add_space(6.0);
        let weak = |s: String| egui::Label::new(RichText::new(s).size(12.0).weak()).wrap();
        for (i, s) in self.nav.signed.iter().enumerate() {
            egui::Frame::NONE.fill(ui.visuals().faint_bg_color).corner_radius(7).inner_margin(8).show(ui, |ui| {
                ui.set_width(ui.available_width());
                // Taking the password off changes the file, so its signatures cannot be judged.
                let (c, about) = if self.lock.is_some() { (Color32::GRAY, "Not checked, as this PDF has a password.".into()) } else { s.about(i + 1 == self.nav.signed.len()) };
                ui.horizontal(|ui| {
                    let (dot, _) = ui.allocate_exact_size(egui::vec2(8.0, 8.0), egui::Sense::hover());
                    ui.painter().circle_filled(dot.center(), 4.0, c);
                    ui.add(egui::Label::new(RichText::new(if s.name.is_empty() { "Signature" } else { &s.name }).strong()).truncate());
                });
                if !s.when.is_empty() { ui.add(weak(s.when.clone())).on_hover_text("By the clock of the computer that signed"); }
                if !s.reason.is_empty() { ui.add(weak(s.reason.clone())); }
                ui.add(weak(about));
            });
            ui.add_space(3.0);
        }
    }
}
