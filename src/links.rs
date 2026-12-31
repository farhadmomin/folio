//! Links on the pages, and the bookmarks of the document.
use hayro::kurbo::{Affine, Rect};
use lopdf::{Dictionary, Document, Object, ObjectId};
use std::collections::{HashMap, HashSet};

#[derive(Clone, Debug, PartialEq)]
pub enum Target {
    /// A page and, if the file says so, a spot on it in PDF units.
    Page(usize, Option<[f32; 2]>),
    Web(String),
    /// Starting programs, opening files and running scripts is left out on purpose.
    Blocked(String),
}

impl Target {
    pub fn about(&self) -> String {
        match self {
            Target::Page(p, _) => format!("Go to page {}", p + 1),
            Target::Web(u) => u.clone(),
            Target::Blocked(s) => format!("Not opened by Folio: {s}"),
        }
    }
}

pub struct Link {
    /// In PDF units.
    pub r: [f32; 4],
    pub to: Target,
}

pub struct Mark {
    pub id: ObjectId,
    pub title: String,
    pub depth: usize,
    pub folded: bool,
    pub to: Option<Target>,
}

#[derive(Default)]
pub struct Nav {
    pub marks: Vec<Mark>,
    pub links: HashMap<usize, Vec<Link>>,
    pub fields: HashMap<usize, Vec<crate::forms::Field>>,
    pub notes: HashMap<usize, Vec<crate::notes::Note>>,
    /// Whether Folio added headers and watermarks.
    pub running: [bool; 2],
    /// Signatures made with a certificate.
    pub signed: Vec<crate::certify::Signed>,
    /// How many pages a change to the file would find. It should be the number of pages shown.
    pub pages: usize,
    /// The file could not be read through, so the lists above are not to be relied on.
    pub failed: bool,
}

pub fn on_screen(r: [f32; 4], tf: Affine) -> [f32; 4] {
    let b = tf.transform_rect_bbox(Rect::new(r[0] as f64, r[1] as f64, r[2] as f64, r[3] as f64));
    [b.x0 as f32, b.y0 as f32, b.x1 as f32, b.y1 as f32]
}

struct Reader<'a> {
    d: &'a Document,
    pages: HashMap<ObjectId, usize>,
    names: HashMap<Vec<u8>, Object>,
}

fn direct<'a>(d: &'a Document, o: &'a Object) -> &'a Object {
    match o {
        Object::Reference(r) => d.get_object(*r).unwrap_or(&Object::Null),
        o => o,
    }
}

fn get<'a>(d: &'a Document, x: &'a Dictionary, k: &[u8]) -> Option<&'a Object> {
    x.get(k).ok().map(|o| direct(d, o)).filter(|o| !matches!(o, Object::Null))
}

fn dict<'a>(d: &'a Document, x: &'a Dictionary, k: &[u8]) -> Option<&'a Dictionary> {
    get(d, x, k)?.as_dict().ok()
}

fn num(o: &Object) -> Option<f32> {
    o.as_float().ok()
}

impl Reader<'_> {
    /// Named places are kept in a tree of lists.
    fn collect(&mut self, node: &Dictionary, seen: &mut HashSet<ObjectId>) {
        let d = self.d;
        if let Some(Object::Array(v)) = get(d, node, b"Names") {
            for p in v.chunks_exact(2) {
                if let Object::String(k, _) = direct(d, &p[0]) {
                    self.names.insert(k.clone(), direct(d, &p[1]).clone());
                }
            }
        }
        if let Some(Object::Array(v)) = get(d, node, b"Kids") {
            for id in v.iter().filter_map(|k| k.as_reference().ok()) {
                if seen.insert(id)
                    && let Ok(k) = d.get_dictionary(id)
                {
                    self.collect(k, seen);
                }
            }
        }
    }

    fn place(&self, o: &Object, depth: usize) -> Option<Target> {
        match direct(self.d, o) {
            Object::String(s, _) | Object::Name(s) if depth < 4 => self.place(self.names.get(s)?, depth + 1),
            Object::Dictionary(x) if depth < 4 => self.place(x.get(b"D").ok()?, depth + 1),
            Object::Array(a) => {
                let page = match a.first()? {
                    Object::Reference(r) => *self.pages.get(r)?,
                    Object::Integer(n) => usize::try_from(*n).ok()?,
                    _ => return None,
                };
                let at = |i: usize| a.get(i).and_then(|o| num(direct(self.d, o)));
                let spot = match a.get(1).and_then(|k| k.as_name().ok()) {
                    Some(b"XYZ") => at(3).map(|y| [at(2).unwrap_or(0.0), y]),
                    Some(b"FitH" | b"FitBH") => at(2).map(|y| [0.0, y]),
                    Some(b"FitR") => at(5).map(|y| [at(2).unwrap_or(0.0), y]),
                    _ => None,
                };
                Some(Target::Page(page, spot))
            }
            _ => None,
        }
    }

    fn target(&self, x: &Dictionary, here: Option<usize>) -> Option<Target> {
        if let Ok(o) = x.get(b"Dest") {
            return self.place(o, 0);
        }
        let a = dict(self.d, x, b"A")?;
        let kind = get(self.d, a, b"S")?.as_name().ok()?;
        match kind {
            b"GoTo" => self.place(a.get(b"D").ok()?, 0),
            b"URI" => {
                let u = String::from_utf8_lossy(get(self.d, a, b"URI")?.as_str().ok()?).trim().to_string();
                Some(if safe(&u) { Target::Web(u) } else { Target::Blocked(u) })
            }
            b"Named" => {
                let last = self.pages.len().saturating_sub(1);
                match (get(self.d, a, b"N")?.as_name().ok()?, here) {
                    (b"FirstPage", _) => Some(Target::Page(0, None)),
                    (b"LastPage", _) => Some(Target::Page(last, None)),
                    (b"NextPage", Some(p)) => Some(Target::Page((p + 1).min(last), None)),
                    (b"PrevPage", Some(p)) => Some(Target::Page(p.saturating_sub(1), None)),
                    _ => None,
                }
            }
            k => Some(Target::Blocked(match k {
                b"Launch" => "it starts a program or file".into(),
                b"GoToR" | b"GoToE" => "it opens another PDF".into(),
                b"JavaScript" => "it runs a script".into(),
                k => String::from_utf8_lossy(k).into_owned(),
            })),
        }
    }

    fn marks(&self) -> Vec<Mark> {
        let mut out = vec![];
        for crate::outline::Item { id, depth, folded } in crate::outline::flat(self.d) {
            let Ok(x) = self.d.get_dictionary(id) else { continue };
            let title = get(self.d, x, b"Title").and_then(|t| lopdf::decode_text_string(t).ok()).unwrap_or_default();
            let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
            out.push(Mark { id, title: if title.is_empty() { "Untitled".into() } else { title }, depth, folded, to: self.target(x, None) });
        }
        out
    }
}

fn safe(u: &str) -> bool {
    let l = u.to_lowercase();
    ["http://", "https://", "mailto:"].iter().any(|s| l.starts_with(s)) && !u.chars().any(char::is_control)
}

pub fn read(bytes: &[u8]) -> Nav {
    let mut nav = Nav::default();
    let Ok(d) = Document::load_mem(bytes) else { return nav };
    let pages = crate::edit::pages(&d);
    nav.pages = pages.len();
    nav.fields = crate::forms::read(&d);
    nav.notes = crate::notes::read(&d);
    nav.running = crate::running::any(&d, &pages);
    nav.signed = crate::certify::signed(&d, bytes);
    let mut r = Reader { d: &d, pages: pages.iter().enumerate().map(|(i, p)| (*p, i)).collect(), names: HashMap::new() };
    let Ok(cat) = d.catalog() else { return nav };
    if let Some(old) = dict(&d, cat, b"Dests") {
        r.names.extend(old.iter().map(|(k, v)| (k.clone(), direct(&d, v).clone())));
    }
    if let Some(tree) = dict(&d, cat, b"Names").and_then(|n| dict(&d, n, b"Dests")) {
        r.collect(tree, &mut HashSet::new());
    }
    nav.marks = r.marks();
    for (i, p) in pages.iter().enumerate() {
        let Some(Object::Array(v)) = d.get_dictionary(*p).ok().and_then(|p| get(&d, p, b"Annots")) else { continue };
        for x in v.iter().filter_map(|a| direct(&d, a).as_dict().ok()) {
            if get(&d, x, b"Subtype").and_then(|s| s.as_name().ok()) != Some(b"Link") {
                continue;
            }
            let area: Vec<f32> = get(&d, x, b"Rect").and_then(|a| a.as_array().ok()).into_iter().flatten().filter_map(|o| num(direct(&d, o))).collect();
            if let (&[a, b, c, e], Some(to)) = (&area[..], r.target(x, Some(i))) {
                nav.links.entry(i).or_default().push(Link { r: [a.min(c), b.min(e), a.max(c), b.max(e)], to });
            }
        }
    }
    nav
}

/// Hand a web or mail address to Windows. Tests do not open anything.
pub fn open(u: &str) -> bool {
    if !safe(u) {
        return false;
    }
    #[cfg(not(test))]
    unsafe {
        use windows::Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL};
        use windows::core::{HSTRING, w};
        // Anything up to 32 is an error code.
        ShellExecuteW(None, w!("open"), &HSTRING::from(u), None, None, SW_SHOWNORMAL).0 as isize > 32
    }
    #[cfg(test)]
    true
}
