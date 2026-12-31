//! Change text that is already in a page.
//!
//! The drawing engine reports every letter with its code in the font. The page's own commands are read
//! alongside, so each letter on screen can be traced to the bytes that draw it. Letters are taken out there,
//! and the new text is added with the same font, size and color. The result is read back before it is used.
use crate::edit::{self, Res};
use crate::engine::{self, Glyph};
use hayro::kurbo::{Affine, Point, Vec2};
use lopdf::{Dictionary, Document, Object, ObjectId, Stream, dictionary};
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::sync::Arc;

/// One line of text that can be changed.
#[derive(Clone)]
pub struct Line {
    pub text: String,
    /// Box in page points, origin top left.
    pub r: [f32; 4],
    pub size: f32,
    pub color: [u8; 3],
    /// For each character of `text`, its letter on the page. Spaces that are only a gap have none.
    letters: Vec<Option<usize>>,
    /// Spaces on the page after the last letter. They go when the end of the line is written again.
    tail: Vec<usize>,
}

pub struct Change<'a> {
    pub text: &'a str,
    pub size: f32,
    pub color: [u8; 3],
    /// Move by this much, in page points.
    pub shift: [f32; 2],
}

pub enum Item {
    Text(Vec<u8>),
    Gap(f64),
}

/// A command that shows text.
pub struct Show {
    pub stream: usize,
    pub range: Range<usize>,
    /// What to write in front if the command also moved to a new line.
    pub lead: String,
    pub items: Vec<Item>,
    font: Option<Object>,
    /// What this and the next commands with the same number stand for, if the page says so.
    means: Option<(usize, String)>,
    /// The next command continues where this one ends.
    pub linked: bool,
    /// The letters it draws, and how many bytes each takes.
    pub letters: Range<usize>,
    pub bytes: usize,
}

pub struct Part {
    pub data: Vec<u8>,
    pub form: Option<ObjectId>,
    pub res: Dictionary,
    /// Forms drawn from here: where the name is written, and which part it is.
    pub kids: Vec<(Range<usize>, usize)>,
    /// How many saved states are left open at the end.
    pub open: usize,
}

/// A page, taken apart.
pub struct Sheet {
    pub glyphs: Vec<Glyph>,
    pub shows: Vec<Show>,
    pub parts: Vec<Part>,
    /// For each letter, its command. Letters without one cannot be changed.
    pub owner: Vec<Option<usize>>,
    fonts: HashMap<Vec<u8>, Font>,
}

/// What is needed from a font: its widths in thousandths, and whether it travels with the file.
struct Font {
    name: String,
    embedded: bool,
    subset: bool,
    ansi: bool,
    /// A standard font without an encoding of its own, so plain letters have their usual codes.
    standard: bool,
    two_byte: bool,
    upright: bool,
    widths: HashMap<u32, f64>,
    other: Option<f64>,
}

pub fn direct<'a>(d: &'a Document, o: &'a Object) -> &'a Object {
    match o {
        Object::Reference(r) => d.get_object(*r).unwrap_or(&Object::Null),
        o => o,
    }
}

pub fn get<'a>(d: &'a Document, x: &'a Dictionary, k: &[u8]) -> Option<&'a Object> {
    x.get(k).ok().map(|o| direct(d, o)).filter(|o| !matches!(o, Object::Null))
}

pub fn sub(d: &Document, x: &Dictionary, k: &[u8]) -> Dictionary {
    get(d, x, k).and_then(|o| o.as_dict().ok()).cloned().unwrap_or_default()
}

pub fn num(o: &Object) -> Option<f64> {
    match o {
        Object::Integer(i) => Some(*i as f64),
        Object::Real(r) => Some(*r as f64),
        _ => None,
    }
}

/// A key that is the same for the same font.
fn key(o: &Object) -> Vec<u8> {
    format!("{o:?}").into_bytes()
}

fn font(d: &Document, o: &Object) -> Font {
    let empty = Dictionary::new();
    let f = direct(d, o).as_dict().unwrap_or(&empty);
    let name = |x: &Dictionary| get(d, x, b"BaseFont").and_then(|n| n.as_name().ok()).map(|n| String::from_utf8_lossy(n).into_owned());
    let kid = get(d, f, b"DescendantFonts").and_then(|a| a.as_array().ok()).and_then(|a| a.first()).and_then(|k| direct(d, k).as_dict().ok());
    let main = kid.unwrap_or(f);
    let desc = sub(d, main, b"FontDescriptor");
    let mut widths = HashMap::new();
    let list = |k: &[u8]| get(d, main, k).and_then(|a| a.as_array().ok());
    let other = if kid.is_some() {
        let w: Vec<&Object> = list(b"W").map(|a| a.iter().map(|o| direct(d, o)).collect()).unwrap_or_default();
        let mut i = 0;
        while i + 1 < w.len() {
            let Some(from) = num(w[i]) else { break };
            if let Ok(a) = w[i + 1].as_array() {
                widths.extend(a.iter().enumerate().filter_map(|(k, v)| Some((from as u32 + k as u32, num(direct(d, v))?))));
                i += 2;
            } else {
                let (Some(to), Some(v)) = (num(w[i + 1]), w.get(i + 2).and_then(|o| num(o))) else { break };
                widths.extend((from as u32..=(to as u32).min(from as u32 + 65535)).map(|c| (c, v)));
                i += 3;
            }
        }
        Some(get(d, main, b"DW").and_then(num).unwrap_or(1000.0))
    } else {
        let first = get(d, f, b"FirstChar").and_then(num).unwrap_or(0.0) as u32;
        widths.extend(list(b"Widths").into_iter().flatten().enumerate().filter_map(|(k, v)| Some((first + k as u32, num(direct(d, v))?))));
        None
    };
    let enc = get(d, f, b"Encoding");
    let ansi = match enc {
        Some(Object::Name(n)) => n == b"WinAnsiEncoding",
        Some(Object::Dictionary(e)) => !e.has(b"Differences") && get(d, e, b"BaseEncoding").and_then(|n| n.as_name().ok()) == Some(b"WinAnsiEncoding"),
        _ => false,
    };
    let name = name(f).or_else(|| name(main)).unwrap_or_default();
    let embedded = ["FontFile", "FontFile2", "FontFile3"].iter().any(|k| desc.has(k.as_bytes()));
    let letters = ["Helvetica", "Times", "Courier", "Arial"].iter().any(|n| name.starts_with(n));
    Font {
        embedded,
        standard: !embedded && kid.is_none() && enc.is_none() && letters,
        subset: name.as_bytes().get(6) == Some(&b'+'),
        ansi: ansi && kid.is_none(),
        two_byte: kid.is_some(),
        upright: !matches!(enc, Some(Object::Name(n)) if n.ends_with(b"V") && kid.is_some())
            && get(d, f, b"Subtype").and_then(|n| n.as_name().ok()) != Some(b"Type3"),
        name,
        widths,
        other,
    }
}

impl Font {
    fn width(&self, code: u32, s: &str) -> f64 {
        // Courier is not in the file, and all its letters are equally wide.
        let fixed = (!self.embedded && self.name.starts_with("Courier")).then_some(600.0 * s.chars().count().max(1) as f64);
        self.widths.get(&code).copied().or(self.other).or(fixed).unwrap_or_else(|| engine::width(s) * 1000.0)
    }

    /// The code of a character this file has not used yet, if the font surely has it.
    fn guess(&self, c: char) -> Option<u32> {
        let b = edit::ansi(c)?;
        let known = self.ansi || (self.standard && c.is_ascii() && c != '\'' && c != '`');
        (known && !self.subset && self.widths.get(&(b as u32)).is_none_or(|w| *w > 0.0)).then_some(b as u32)
    }

    /// The standard font that looks most like this one.
    fn spare(&self) -> &'static str {
        let n = self.name.to_lowercase();
        let has = |l: &[&str]| l.iter().any(|w| n.contains(w));
        let bold = has(&["bold", "black", "heavy", "semibold", "demi", "cmbx", "sfbx"]);
        let slant = has(&["italic", "oblique", "cmti", "sfti", "-it"]);
        let kind = if has(&["courier", "mono", "consol", "cmtt", "lmtt", "sftt", "txtt", "typewriter", "code"]) {
            0
        } else if !has(&["sans"]) && has(&["times", "roman", "serif", "georgia", "garamond", "cambria", "book", "minion", "palatino", "cmr", "cmbx", "cmti", "lmr", "sfrm", "sfbx", "sfti", "sfcc", "nimbusrom", "century", "caslon"]) {
            1
        } else {
            2
        };
        [
            ["Courier", "Courier-Bold", "Courier-Oblique", "Courier-BoldOblique"],
            ["Times-Roman", "Times-Bold", "Times-Italic", "Times-BoldItalic"],
            ["Helvetica", "Helvetica-Bold", "Helvetica-Oblique", "Helvetica-BoldOblique"],
        ][kind][bold as usize + 2 * slant as usize]
    }
}

pub enum Tok {
    Num(f64),
    Text(Vec<u8>),
    Name(Vec<u8>),
    Op(Vec<u8>),
    Open,
    Close,
    Other,
}

/// Split page commands into words, with the place of each.
pub struct Words<'a> {
    pub b: &'a [u8],
    pub at: usize,
}

fn blank(c: u8) -> bool {
    matches!(c, 0 | 9 | 10 | 12 | 13 | 32)
}

fn hex(c: u8) -> Option<u8> {
    (c as char).to_digit(16).map(|d| d as u8)
}

impl Words<'_> {
    pub fn next(&mut self) -> Option<(Tok, Range<usize>)> {
        let b = self.b;
        loop {
            while self.at < b.len() && blank(b[self.at]) {
                self.at += 1;
            }
            if self.at < b.len() && b[self.at] == b'%' {
                while self.at < b.len() && !matches!(b[self.at], 10 | 13) {
                    self.at += 1;
                }
            } else {
                break;
            }
        }
        let from = self.at;
        let c = *b.get(from)?;
        self.at += 1;
        let peek = b.get(self.at).copied();
        let plain = |c: u8| !blank(c) && !b"()<>[]{}/%".contains(&c);
        let tok = match c {
            b'(' => Tok::Text(self.string()),
            b'<' if peek != Some(b'<') => {
                let mut v = vec![];
                while self.at < b.len() && b[self.at] != b'>' {
                    v.extend(hex(b[self.at]));
                    self.at += 1;
                }
                self.at += 1;
                Tok::Text(v.chunks(2).map(|p| p[0] << 4 | p.get(1).unwrap_or(&0)).collect())
            }
            b'<' | b'>' => {
                self.at += (peek == Some(c)) as usize;
                Tok::Other
            }
            b'[' => Tok::Open,
            b']' => Tok::Close,
            b'{' | b'}' | b')' => Tok::Other,
            _ => {
                while self.at < b.len() && plain(b[self.at]) {
                    self.at += 1;
                }
                let w = &b[from..self.at];
                if c == b'/' {
                    let mut v = vec![];
                    let mut i = 1;
                    while i < w.len() {
                        if w[i] == b'#'
                            && let (Some(x), Some(y)) = (w.get(i + 1).and_then(|c| hex(*c)), w.get(i + 2).and_then(|c| hex(*c)))
                        {
                            v.push(x << 4 | y);
                            i += 3;
                        } else {
                            v.push(w[i]);
                            i += 1;
                        }
                    }
                    Tok::Name(v)
                } else if c.is_ascii_digit() || b"+-.".contains(&c) {
                    std::str::from_utf8(w).ok().and_then(|s| s.parse().ok()).map_or(Tok::Num(0.0), Tok::Num)
                } else {
                    Tok::Op(w.to_vec())
                }
            }
        };
        self.at = self.at.min(b.len());
        Some((tok, from..self.at))
    }

    fn string(&mut self) -> Vec<u8> {
        let (mut v, mut deep) = (vec![], 1);
        while let Some(&c) = self.b.get(self.at) {
            self.at += 1;
            match c {
                b'(' => deep += 1,
                b')' => {
                    deep -= 1;
                    if deep == 0 {
                        break;
                    }
                }
                b'\\' => {
                    let Some(&n) = self.b.get(self.at) else { break };
                    self.at += 1;
                    match n {
                        b'n' => v.push(10),
                        b'r' => v.push(13),
                        b't' => v.push(9),
                        b'b' => v.push(8),
                        b'f' => v.push(12),
                        b'0'..=b'7' => {
                            let mut x = (n - b'0') as u32;
                            for _ in 0..2 {
                                match self.b.get(self.at) {
                                    Some(d @ b'0'..=b'7') => {
                                        x = x * 8 + (d - b'0') as u32;
                                        self.at += 1;
                                    }
                                    _ => break,
                                }
                            }
                            v.push(x as u8);
                        }
                        13 => self.at += (self.b.get(self.at) == Some(&10)) as usize,
                        10 => {}
                        n => v.push(n),
                    }
                    continue;
                }
                _ => {}
            }
            v.push(c);
        }
        v
    }

    /// Step over the data of a picture written among the commands.
    pub fn skip_picture(&mut self) {
        while let Some((t, _)) = self.next() {
            if matches!(t, Tok::Op(o) if o == b"ID") {
                break;
            }
        }
        let b = self.b;
        while self.at + 3 < b.len() {
            if blank(b[self.at]) && &b[self.at + 1..self.at + 3] == b"EI" && blank(b[self.at + 3]) {
                self.at += 3;
                return;
            }
            self.at += 1;
        }
        self.at = b.len();
    }
}

struct Reader<'a> {
    d: &'a Document,
    parts: Vec<Part>,
    shows: Vec<Show>,
    /// How many texts were given in words.
    told: usize,
}

/// Text as the document itself writes it, outside of pages.
fn words(b: &[u8]) -> String {
    match b {
        [0xFE, 0xFF, b @ ..] => String::from_utf16_lossy(&b.chunks_exact(2).map(|p| (p[0] as u16) << 8 | p[1] as u16).collect::<Vec<_>>()),
        [0xEF, 0xBB, 0xBF, b @ ..] => String::from_utf8_lossy(b).into_owned(),
        b => b.iter().map(|c| *c as char).collect(),
    }
}

impl Reader<'_> {
    fn read(&mut self, data: Vec<u8>, res: Dictionary, form: Option<ObjectId>, mut font: Option<Object>, depth: usize) -> usize {
        let me = self.parts.len();
        self.parts.push(Part { data: vec![], form, res: res.clone(), kids: vec![], open: 0 });
        let (fonts, forms) = (sub(self.d, &res, b"Font"), sub(self.d, &res, b"XObject"));
        let mut w = Words { b: &data, at: 0 };
        let mut args: Vec<(Tok, Range<usize>)> = vec![];
        let mut saved = vec![];
        let mut last: Option<usize> = None;
        let mut marked: Vec<Option<(usize, String)>> = vec![];
        while let Some((t, r)) = w.next() {
            let Tok::Op(op) = t else {
                args.push((t, r));
                continue;
            };
            let name = |i: usize| args.iter().rev().nth(i).and_then(|a| if let Tok::Name(n) = &a.0 { Some(n.clone()) } else { None });
            match &op[..] {
                b"true" | b"false" | b"null" => {
                    args.push((Tok::Other, r));
                    continue;
                }
                b"q" => saved.push(font.clone()),
                b"Q" => {
                    if let Some(f) = saved.pop() {
                        font = f;
                    }
                }
                b"BI" => w.skip_picture(),
                b"BMC" => marked.push(None),
                b"BDC" => {
                    let at = args.iter().position(|a| matches!(&a.0, Tok::Name(n) if n == b"ActualText"));
                    let s = at.and_then(|i| if let Some((Tok::Text(s), _)) = args.get(i + 1) { Some(words(s)) } else { None });
                    self.told += s.is_some() as usize;
                    marked.push(s.map(|s| (self.told, s)));
                }
                b"EMC" => drop(marked.pop()),
                b"Tf" => font = name(1).and_then(|n| fonts.get(&n).ok().cloned()),
                b"Td" | b"TD" | b"Tm" | b"T*" | b"BT" | b"ET" => last = None,
                b"Do" => {
                    let id = name(0).and_then(|n| forms.get(&n).ok()?.as_reference().ok());
                    if let Some(id) = id.filter(|_| depth < 12)
                        && let Ok(Object::Stream(s)) = self.d.get_object(id)
                        && s.dict.get(b"Subtype").and_then(|n| n.as_name()).ok() == Some(b"Form")
                        && let Ok(c) = s.get_plain_content()
                    {
                        let own = if s.dict.has(b"Resources") { sub(self.d, &s.dict, b"Resources") } else { res.clone() };
                        let kid = self.read(c, own, Some(id), font.clone(), depth + 1);
                        self.parts[me].kids.push((args.last().unwrap().1.clone(), kid));
                    }
                }
                b"Tj" | b"TJ" | b"'" | b"\"" => {
                    let mut lead = String::new();
                    let nums: Vec<f64> = args.iter().filter_map(|a| if let Tok::Num(n) = a.0 { Some(n) } else { None }).collect();
                    if op == b"\"" && nums.len() >= 2 {
                        lead = format!("{} Tw {} Tc ", nums[0], nums[1]);
                    }
                    if op != b"Tj" && op != b"TJ" {
                        lead += "T* ";
                        last = None;
                    }
                    let start = args.first().map_or(r.start, |a| a.1.start);
                    let array = op == b"TJ";
                    let items = args
                        .drain(..)
                        .filter_map(|a| match a.0 {
                            Tok::Text(t) => Some(Item::Text(t)),
                            Tok::Num(n) if array => Some(Item::Gap(n)),
                            _ => None,
                        })
                        .collect();
                    if let Some(l) = last {
                        self.shows[l].linked = true;
                    }
                    last = Some(self.shows.len());
                    self.shows.push(Show { stream: me, range: start..r.end, lead, items, font: font.clone(), means: marked.iter().flatten().next().filter(|m| m.1.chars().count() <= 12).cloned(), linked: false, letters: 0..0, bytes: 1 });
                }
                _ => {}
            }
            args.clear();
        }
        self.parts[me].open = saved.len();
        self.parts[me].data = data;
        me
    }
}

/// Take a page apart. `d` and `bytes` are the same document.
pub fn sheet(d: &Document, bytes: &Arc<Vec<u8>>, page: usize) -> Res<Sheet> {
    let glyphs = engine::open(bytes)?.pages().get(page).map(engine::glyphs).ok_or("Page not found")?;
    parts_of(d, glyphs, edit::page(d, page)?)
}

fn parts_of(d: &Document, glyphs: Vec<Glyph>, id: ObjectId) -> Res<Sheet> {
    let mut data = vec![];
    for c in d.get_page_contents(id) {
        if let Ok(Object::Stream(s)) = d.get_object(c) {
            data.extend(s.get_plain_content().map_err(|e| e.to_string())?);
            data.push(b'\n');
        }
    }
    let res = edit::inherited(d, id, b"Resources").map(|o| direct(d, &o).as_dict().cloned().unwrap_or_default()).unwrap_or_default();
    let mut rd = Reader { d, parts: vec![], shows: vec![], told: 0 };
    rd.read(data, res, None, None, 0);
    let Reader { parts, mut shows, .. } = rd;
    let mut fonts: HashMap<Vec<u8>, Font> = HashMap::new();
    let mut owner = vec![None; glyphs.len()];
    let mut at = 0;
    for (i, s) in shows.iter_mut().enumerate() {
        let Some(o) = &s.font else { continue };
        let f = fonts.entry(key(o)).or_insert_with(|| font(d, o));
        s.bytes = 1 + f.two_byte as usize;
        let codes: Vec<u32> = s.items.iter().filter_map(|x| if let Item::Text(t) = x { Some(t) } else { None }).flat_map(|t| t.chunks(s.bytes).map(code)).collect();
        let run = glyphs[at..].iter().take_while(|g| g.run == glyphs[at].run).count();
        // Commands in hidden layers draw nothing, so they have no letters.
        if !codes.is_empty() && run == codes.len() && glyphs[at..at + run].iter().zip(&codes).all(|(g, c)| g.code == *c) {
            s.letters = at..at + run;
            owner[at..at + run].fill(Some(i));
            at += run;
            if at == glyphs.len() {
                break;
            }
        }
    }
    Ok(Sheet { glyphs, shows, parts, owner, fonts })
}

/// A font, as far as other programs need to know it.
#[derive(Clone, Debug, PartialEq)]
pub struct Face {
    /// Without the letters that mark a font with only some characters.
    pub name: String,
    pub bold: bool,
    pub italic: bool,
    pub serif: bool,
    pub mono: bool,
    /// Small capitals in place of small letters.
    pub caps: bool,
}

fn face(d: &Document, o: &Object) -> Face {
    let empty = Dictionary::new();
    let f = direct(d, o).as_dict().unwrap_or(&empty);
    let kid = get(d, f, b"DescendantFonts").and_then(|a| a.as_array().ok()).and_then(|a| a.first()).and_then(|k| direct(d, k).as_dict().ok());
    let desc = sub(d, kid.unwrap_or(f), b"FontDescriptor");
    let flags = get(d, &desc, b"Flags").and_then(num).unwrap_or(0.0) as u32;
    let known = font(d, o);
    let name = known.name.split_once('+').filter(|p| p.0.len() == 6).map_or(&known.name[..], |p| p.1).to_string();
    // The stand-in has the right style, and tells from the name.
    let like = known.spare();
    let heavy = get(d, &desc, b"FontWeight").and_then(num).is_some_and(|w| w >= 600.0);
    Face {
        bold: like.contains("Bold") || heavy || flags & (1 << 18) != 0,
        italic: like.contains("Italic") || like.contains("Oblique") || flags & 64 != 0,
        serif: like.starts_with("Times") || (flags & 2 != 0 && !name.to_lowercase().contains("sans")),
        mono: like.starts_with("Courier") || flags & 1 != 0,
        caps: ["csc", "caps", "smcp", "-sc", "scosf"].iter().any(|w| name.to_lowercase().contains(w)),
        name,
    }
}

/// The fonts of a page, and which letter uses which. `faces` holds those of all pages.
pub fn told(d: &Document, page: &hayro::hayro_interpret::hayro_syntax::page::Page, id: ObjectId, faces: &mut Vec<Face>) -> engine::Told {
    let mut out = engine::Told::default();
    let Ok(s) = parts_of(d, engine::glyphs(page), id) else { return out };
    let mut known: HashMap<Vec<u8>, usize> = HashMap::new();
    let mut last = 0;
    for x in &s.shows {
        let Some(o) = &x.font else { continue };
        let n = *known.entry(key(o)).or_insert_with(|| {
            let f = face(d, o);
            faces.iter().position(|k| *k == f).unwrap_or_else(|| {
                faces.push(f);
                faces.len() - 1
            })
        });
        for g in &s.glyphs[x.letters.clone()] {
            let spot = engine::spot(g.at, g.code);
            out.faces.insert(spot, n);
            if let Some((k, t)) = &x.means {
                out.means.insert(spot, if *k == last { String::new() } else { t.clone() });
                last = *k;
            }
        }
    }
    out
}

fn code(b: &[u8]) -> u32 {
    b.iter().fold(0, |a, b| a << 8 | *b as u32)
}

impl Sheet {
    fn font_of(&self, g: usize) -> Option<(&Font, &Object)> {
        let o = self.shows[self.owner[g]?].font.as_ref()?;
        Some((self.fonts.get(&key(o))?, o))
    }

    /// The length of a thousand units along the line. Stand-in fonts are stretched, so their height is used.
    pub fn em(&self, g: usize) -> f64 {
        let (a, u) = (self.glyphs[g].along.hypot(), self.glyphs[g].up.hypot());
        if self.font_of(g).is_some_and(|f| f.0.embedded) { a } else { u }
    }

    pub fn width(&self, g: usize) -> f64 {
        self.font_of(g).map_or(500.0, |f| f.0.width(self.glyphs[g].code, &self.glyphs[g].s)) / 1000.0 * self.em(g)
    }

    /// The space between two letters if the second continues the line of the first.
    pub fn follows(&self, a: usize, b: usize) -> Option<f64> {
        let (p, g) = (&self.glyphs[a], &self.glyphs[b]);
        let (dir, size) = (g.along.normalize(), g.up.hypot());
        let d = g.at - p.at;
        let gap = d.dot(dir) - self.width(a);
        let near = (p.up.hypot() - size).abs() < size * 0.45 && d.cross(dir).abs() < size * 0.4;
        (near && p.along.normalize().dot(dir) > 0.99 && gap > -0.6 * size && gap < 1.6 * size).then_some(gap)
    }

    /// All lines that can be changed.
    pub fn lines(&self) -> Vec<Line> {
        let mut out: Vec<Line> = vec![];
        let mut last: Option<usize> = None;
        for (i, g) in self.glyphs.iter().enumerate() {
            let fit = g.seen && self.font_of(i).is_some_and(|f| f.0.upright) && g.along.hypot() > 0.0 && g.up.hypot() > 0.0;
            if !fit {
                last = None;
                continue;
            }
            let (dir, size) = (g.along.normalize(), g.up.hypot());
            let w = self.width(i);
            let area = |to: f64| {
                let (a, b) = (g.at + g.up * 0.8, g.at - g.up * 0.22 + dir * to);
                [a.x.min(b.x) as f32, a.y.min(b.y) as f32, a.x.max(b.x) as f32, a.y.max(b.y) as f32]
            };
            let gap = last.and_then(|l| self.follows(l, i));
            let r = area(w);
            let s = if g.s.is_empty() { "\u{fffd}" } else { &g.s };
            match (gap, out.last_mut()) {
                (Some(gap), Some(l)) => {
                    if gap > 0.17 * size && !l.text.ends_with(' ') && s != " " {
                        l.text.push(' ');
                        l.letters.push(None);
                    }
                    l.text += s;
                    l.letters.extend(s.chars().map(|_| Some(i)));
                    l.r = [l.r[0].min(r[0]), l.r[1].min(r[1]), l.r[2].max(r[2]), l.r[3].max(r[3])];
                }
                _ => out.push(Line { text: s.into(), r, size: size as f32, color: g.color, letters: s.chars().map(|_| Some(i)).collect(), tail: vec![] }),
            }
            last = Some(i);
        }
        out.retain(|l| !l.text.trim().is_empty());
        // Files often draw parts of a line at different times.
        let mut i = 0;
        while i < out.len() {
            let end = out[i].letters.iter().rev().flatten().next().copied();
            let next = (0..out.len()).filter(|j| *j != i).find_map(|j| {
                let start = out[j].letters.iter().flatten().next()?;
                Some((j, self.follows(end?, *start).filter(|g| *g > -0.25 * out[i].size as f64)?))
            });
            let Some((j, gap)) = next else {
                i += 1;
                continue;
            };
            let more = out.remove(j);
            i -= (j < i) as usize;
            let l = &mut out[i];
            if gap > 0.17 * l.size as f64 && !l.text.ends_with(' ') && !more.text.starts_with(' ') {
                l.text.push(' ');
                l.letters.push(None);
            }
            l.text += &more.text;
            l.letters.extend(more.letters);
            l.r = [l.r[0].min(more.r[0]), l.r[1].min(more.r[1]), l.r[2].max(more.r[2]), l.r[3].max(more.r[3])];
        }
        // Spaces at the end are not worth showing.
        for l in &mut out {
            let n = l.text.trim_end().chars().count();
            l.text = l.text.trim_end().into();
            l.tail = l.letters.split_off(n).into_iter().flatten().collect();
        }
        out
    }
}

/// Change one line. Returns the new file and how many letters needed a stand-in font.
pub fn change(bytes: &Arc<Vec<u8>>, page: usize, to_screen: Affine, line: &Line, c: &Change) -> Res<(Vec<u8>, usize)> {
    let mut d = edit::load(bytes)?;
    let sheet = sheet(&d, bytes, page)?;
    let old: Vec<char> = line.text.chars().collect();
    let new: Vec<char> = c.text.trim_end().chars().map(|c| if c.is_whitespace() { ' ' } else { c }).collect();
    let restyled = (c.size - line.size).abs() > 0.01 || c.color != line.color || c.shift != [0.0; 2];
    // Letters before the first difference stay exactly as they are.
    let mut keep = if restyled { 0 } else { old.iter().zip(&new).take_while(|(a, b)| a == b).count() };
    if keep == old.len() && keep == new.len() {
        return Ok((bytes.to_vec(), 0));
    }
    // Start at a letter of its own: not inside a joined "fi", and not at a gap.
    while keep > 0 && (keep >= old.len() || line.letters[keep].is_none() || line.letters[keep] == line.letters[keep - 1]) {
        keep -= 1;
    }
    let gone: HashSet<usize> = line.letters[keep..].iter().flatten().chain(&line.tail).copied().collect();
    let first = line.letters[keep..].iter().flatten().next().copied().ok_or("Nothing to change")?;
    let g = &sheet.glyphs[first];
    // New letters look like the one before them.
    let model = line.letters[..keep].iter().rev().flatten().next().copied().unwrap_or(first);
    let (f, f_obj) = sheet.font_of(model).ok_or("This text cannot be changed.")?;
    let f_key = key(f_obj);

    // Codes this font is known to have, from this page and, if needed, from others.
    let mut codes: HashMap<char, u32> = HashMap::new();
    let learn = |s: &Sheet, codes: &mut HashMap<char, u32>| {
        for (i, g) in s.glyphs.iter().enumerate() {
            let mut cs = g.s.chars();
            if let (Some(ch), None) = (cs.next(), cs.next())
                && !codes.contains_key(&ch)
                && s.font_of(i).is_some_and(|f| key(f.1) == f_key)
            {
                codes.insert(ch, g.code);
            }
        }
    };
    learn(&sheet, &mut codes);
    let text = &new[keep.min(new.len())..];
    // Letters after the change keep their own look. `own[i]` is the letter on the page that text[i] came from.
    let mut own: Vec<Option<usize>> = vec![None; text.len()];
    if restyled {
        for (o, l) in own.iter_mut().zip(&line.letters).zip(old.iter().zip(&new)).take_while(|x| x.1.0 == x.1.1).map(|x| x.0) {
            *o = *l;
        }
    }
    // A letter that is only written again because one follows it keeps its look too.
    if !restyled {
        for (i, o) in own.iter_mut().enumerate().take_while(|(i, _)| old.get(keep + i) == text.get(*i)) {
            *o = line.letters[keep + i];
        }
    }
    let same = own.iter().filter(|o| o.is_some()).count();
    for k in 0..text.len().saturating_sub(same).min(old.len() - keep) {
        let (a, b) = (text.len() - 1 - k, old.len() - 1 - k);
        if text[a] != old[b] || own[a].is_some() {
            break;
        }
        own[a] = line.letters[b];
    }
    // A joined letter such as "fi" is only kept whole.
    let mut a = 0;
    while a < own.len() {
        let n = own[a..].iter().take_while(|o| **o == own[a]).count();
        if own[a].is_some_and(|g| sheet.glyphs[g].s.chars().count() != n) {
            own[a..a + n].fill(None);
        }
        a += n;
    }
    let missing = |codes: &HashMap<char, u32>| text.iter().zip(&own).any(|(c, o)| o.is_none() && *c != ' ' && !codes.contains_key(c) && f.guess(*c).is_none());
    if missing(&codes) && matches!(f_obj, Object::Reference(_)) {
        let near = (1..40usize).flat_map(|k| [page.checked_sub(k), Some(page + k)]).flatten().filter(|p| *p < edit::pages(&d).len());
        for p in near.take(40) {
            if let Ok(s) = self::sheet(&d, bytes, p) {
                learn(&s, &mut codes);
            }
            if !missing(&codes) {
                break;
            }
        }
    }

    // Usual space between words and between letters on this line, in thousandths.
    let (mut words, mut letters) = (vec![], vec![]);
    let real: Vec<usize> = line.letters.iter().flatten().copied().collect();
    for w in real.windows(2).filter(|w| w[0] != w[1]) {
        let (a, b) = (&sheet.glyphs[w[0]], &sheet.glyphs[w[1]]);
        let em = sheet.em(w[0]);
        let ahead = (b.at - a.at).dot(a.along.normalize());
        if a.s == " " {
            words.push(ahead / em * 1000.0);
        } else {
            let free = (ahead - sheet.width(w[0])) / em * 1000.0;
            if free > 170.0 { words.push(free) } else if b.s != " " { letters.push(free) }
        }
    }
    let middle = |v: &mut Vec<f64>| {
        v.sort_by(f64::total_cmp);
        v.get(v.len() / 2).copied()
    };
    let space_width = codes.get(&' ').map(|c| f.width(*c, " "));
    let space = middle(&mut words).or(space_width).unwrap_or(260.0);
    let track = middle(&mut letters).filter(|t| t.abs() > 8.0 && letters.len() > 3).unwrap_or(0.0);

    // The new text, in the original font wherever it has the letter.
    let grow = (c.size / line.size) as f64;
    let mut body = String::new();
    let mut names: Vec<(String, Object)> = vec![];
    let mut set = String::new();
    let mut lost = 0;
    let mut like = model;
    let mut prev = None;
    let rise_of = |k: usize| (sheet.glyphs[k].at - g.at).dot(g.up.normalize());
    let base = sub(&d, &sheet.parts[0].res, b"Font");
    for (ch, from) in text.iter().zip(&own) {
        if from.is_some() && *from == prev {
            continue;
        }
        prev = *from;
        like = from.unwrap_or(like);
        let (lf, lo) = sheet.font_of(like).ok_or("This text cannot be changed.")?;
        let same_font = key(lo) == f_key;
        let code = from.map(|k| sheet.glyphs[k].code).or_else(|| if same_font { codes.get(ch).copied() } else { None }).or_else(|| lf.guess(*ch));
        // A space is written as a letter if the font has one, so other programs can read it.
        let (font, shown) = match code {
            Some(k) => (lo.clone(), bytes_of(k, lf)),
            None if *ch == ' ' => {
                body += &format!("[{:.0}] TJ ", -space);
                continue;
            }
            None => {
                let b = edit::ansi(*ch).ok_or_else(|| format!("“{ch}” is not in this PDF's font, and Folio's stand-in fonts do not have it either."))?;
                lost += 1;
                (dictionary! { "Type" => "Font", "Subtype" => "Type1", "BaseFont" => lf.spare(), "Encoding" => "WinAnsiEncoding" }.into(), format!("{b:02x}"))
            }
        };
        let name = match names.iter().find(|n| key(&n.1) == key(&font)) {
            Some(n) => n.0.clone(),
            None => {
                let n = (0..).map(|n| format!("FolioT{n}")).find(|n| !base.has(n.as_bytes()) && names.iter().all(|m| m.0 != *n)).unwrap();
                names.push((n.clone(), font));
                n
            }
        };
        let l = &sheet.glyphs[like];
        let col = if c.color != line.color { c.color } else { l.color };
        let [r, gr, b] = col.map(|v| v as f32 / 255.0);
        let rise = rise_of(like) * grow;
        let rise = if rise.abs() < 0.05 { 0.0 } else { rise };
        let now = format!("/{name} {:.4} Tf {r:.4} {gr:.4} {b:.4} rg {rise:.3} Ts ", l.up.hypot() * grow);
        if now != set {
            body += &now;
            set = now;
        }
        if *ch == ' ' && from.is_none_or(|k| sheet.glyphs[k].s == " ") {
            // The letter spacing also widens the space.
            let w = code.map_or(0.0, |k| lf.width(k, " "));
            body += &format!("[<{shown}> {:.0}] TJ ", w + track - space);
        } else {
            body += &format!("<{shown}> Tj ");
        }
    }

    // Take the old letters out, command by command.
    let mut fixes: Vec<Vec<(Range<usize>, String)>> = sheet.parts.iter().map(|_| vec![]).collect();
    for s in sheet.shows.iter().filter(|s| s.letters.clone().any(|l| gone.contains(&l))) {
        fixes[s.stream].push((s.range.clone(), without(&sheet, s, &gone)));
    }

    // Forms may be used on other pages, so changed ones get a copy of their own.
    let mut made: HashMap<usize, ObjectId> = HashMap::new();
    let mut data = vec![];
    let mut res = Dictionary::new();
    for i in (0..sheet.parts.len()).rev() {
        let part = &sheet.parts[i];
        let mut own = part.res.clone();
        let mut forms = sub(&d, &own, b"XObject");
        for (at, kid) in &part.kids {
            if let Some(id) = made.get(kid) {
                let name = format!("FolioX{}", id.0);
                fixes[i].push((at.clone(), format!("/{name}")));
                forms.set(name, *id);
            }
        }
        own.set("XObject", forms);
        fixes[i].sort_by_key(|f| std::cmp::Reverse(f.0.start));
        let mut b = part.data.clone();
        for (at, s) in &fixes[i] {
            b.splice(at.clone(), s.bytes());
        }
        match part.form {
            Some(id) if !fixes[i].is_empty() => {
                let mut dict = d.get_object(id).and_then(|o| o.as_stream()).map_err(|e| e.to_string())?.dict.clone();
                for k in [&b"Filter"[..], b"DecodeParms", b"Length"] {
                    dict.remove(k);
                }
                dict.set("Resources", own);
                let mut s = Stream::new(dict, b);
                let _ = s.compress();
                made.insert(i, d.add_object(s));
            }
            None => (data, res) = (b, own),
            _ => {}
        }
    }

    let mut out = b"q\n".to_vec();
    out.extend(data);
    out.extend("\nQ".repeat(sheet.parts[0].open + 1).bytes());
    if !body.is_empty() {
        let inv = to_screen.inverse();
        let zero = inv * Point::ZERO;
        let turn = |v: Vec2| inv * v.to_point() - zero;
        let (x, y) = (turn(g.along * (sheet.em(first) / g.along.hypot()) / g.up.hypot()), turn(g.up / g.up.hypot()));
        let p = inv * (g.at + Vec2::new(c.shift[0] as f64, c.shift[1] as f64));
        let tc = if track != 0.0 { format!("{:.4} Tc ", track / 1000.0 * g.up.hypot() * grow) } else { String::new() };
        out.extend(format!("\nq BT {tc}{:.6} {:.6} {:.6} {:.6} {:.4} {:.4} Tm {body}ET Q", x.x, x.y, y.x, y.y, p.x, p.y).bytes());
        let mut fonts = sub(&d, &res, b"Font");
        for (n, f) in names {
            fonts.set(n, f);
        }
        res.set("Font", fonts);
    }
    let mut s = Stream::new(dictionary! {}, out);
    let _ = s.compress();
    let s = d.add_object(s);
    let id = edit::page(&d, page)?;
    let p = d.get_dictionary_mut(id).map_err(|e| e.to_string())?;
    p.set("Contents", s);
    p.set("Resources", res);
    // Drops the old page commands, so removed words do not stay in the file.
    d.prune_objects();
    let done = edit::save(&mut d)?;
    check(&sheet, &gone, text, &done, page)?;
    Ok((done, lost))
}

fn bytes_of(k: u32, f: &Font) -> String {
    if f.two_byte { format!("{k:04x}") } else { format!("{k:02x}") }
}

/// Write a text command again without some letters. What follows stays where it was.
fn without(sheet: &Sheet, s: &Show, gone: &HashSet<usize>) -> String {
    let mut out = String::from("[");
    let mut l = s.letters.start;
    let mut skip = false;
    for i in &s.items {
        match i {
            // Gaps after a removed letter are part of the distance below.
            Item::Gap(n) if !skip => out += &format!(" {n}"),
            Item::Gap(_) => {}
            Item::Text(t) => {
                for b in t.chunks(s.bytes) {
                    skip = gone.contains(&l);
                    if skip {
                        let g = &sheet.glyphs[l];
                        let next = (l + 1 < s.letters.end || s.linked).then(|| sheet.glyphs.get(l + 1)).flatten();
                        let ahead = next.map_or(sheet.width(l), |n| (n.at - g.at).dot(g.along.normalize()));
                        out += &format!(" {:.3}", -ahead / sheet.em(l) * 1000.0);
                    } else {
                        out += &format!("<{}>", b.iter().map(|b| format!("{b:02x}")).collect::<String>());
                    }
                    l += 1;
                }
            }
        }
    }
    let keeps = s.linked || s.letters.clone().any(|l| !gone.contains(&l));
    if keeps { format!("{}{out}] TJ", s.lead) } else { s.lead.clone() }
}

/// Read the page again: all other letters must be where they were, and the new text must be there.
fn check(before: &Sheet, gone: &HashSet<usize>, text: &[char], done: &[u8], page: usize) -> Res<()> {
    let bad = || "This line is stored in a way Folio cannot change safely, so nothing was changed.".to_string();
    let b = Arc::new(done.to_vec());
    let after = engine::open(&b)?.pages().get(page).map(engine::glyphs).ok_or_else(bad)?;
    let kept: Vec<&Glyph> = before.glyphs.iter().enumerate().filter(|(i, _)| !gone.contains(i)).map(|g| g.1).collect();
    if after.len() < kept.len() || kept.iter().zip(&after).any(|(a, b)| a.code != b.code || a.s != b.s || (a.at - b.at).hypot() > 0.7) {
        return Err(bad());
    }
    let read: String = after[kept.len()..].iter().flat_map(|g| g.s.chars()).filter(|c| !c.is_whitespace()).collect();
    let want: String = text.iter().filter(|c| !c.is_whitespace()).collect();
    if read != want { Err(bad()) } else { Ok(()) }
}
