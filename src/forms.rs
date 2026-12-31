//! Form fields: reading them, and filling them in with an appearance every viewer shows.
use crate::edit::{self, Res};
use lopdf::{Dictionary, Document, Object, ObjectId, Stream, StringFormat, dictionary};
use std::collections::HashMap;

#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    Text { lines: bool, max: Option<usize>, secret: bool },
    /// The name of the state that means "ticked".
    Check(String),
    Radio(String),
    /// What the file stores and what the reader sees.
    Choice(Vec<(String, String)>),
    Sign,
}

#[derive(Clone, Debug)]
pub struct Field {
    /// In PDF units.
    pub r: [f32; 4],
    pub id: ObjectId,
    pub kind: Kind,
    pub value: String,
    pub name: String,
    pub size: f32,
}

impl Field {
    pub fn ticked(&self) -> bool {
        matches!(&self.kind, Kind::Check(on) | Kind::Radio(on) if *on == self.value)
    }
}

fn direct<'a>(d: &'a Document, o: &'a Object) -> &'a Object {
    match o {
        Object::Reference(r) => d.get_object(*r).unwrap_or(&Object::Null),
        o => o,
    }
}

fn own<'a>(d: &'a Document, x: &'a Dictionary, k: &[u8]) -> Option<&'a Object> {
    x.get(k).ok().map(|o| direct(d, o)).filter(|o| !matches!(o, Object::Null))
}

/// A field setting, which may be kept in a parent.
fn up<'a>(d: &'a Document, id: ObjectId, k: &[u8]) -> Option<&'a Object> {
    let mut x = d.get_dictionary(id).ok()?;
    for _ in 0..32 {
        if let Some(o) = own(d, x, k) {
            return Some(o);
        }
        x = own(d, x, b"Parent")?.as_dict().ok()?;
    }
    None
}

fn form(d: &Document) -> Option<&Dictionary> {
    own(d, d.catalog().ok()?, b"AcroForm")?.as_dict().ok()
}

fn string(o: &Object) -> String {
    match o {
        Object::Name(n) => name(n),
        Object::Stream(s) => String::from_utf8_lossy(&s.get_plain_content().unwrap_or_default()).into_owned(),
        Object::Array(a) => a.first().map(string).unwrap_or_default(),
        o => lopdf::decode_text_string(o).unwrap_or_default().trim_start_matches('\u{feff}').to_string(),
    }
}

fn number(d: &Document, id: ObjectId, k: &[u8]) -> i64 {
    up(d, id, k).and_then(|o| o.as_i64().ok()).unwrap_or(0)
}

fn rect(d: &Document, x: &Dictionary) -> Option<[f32; 4]> {
    let v: Vec<f32> = own(d, x, b"Rect")?.as_array().ok()?.iter().filter_map(|o| direct(d, o).as_float().ok()).collect();
    let &[a, b, c, e] = &v[..] else { return None };
    Some([a.min(c), b.min(e), a.max(c), b.max(e)])
}

/// A name of the PDF with one letter for each byte, so it can be written back exactly as it was.
fn name(n: &[u8]) -> String {
    n.iter().map(|b| *b as char).collect()
}

fn bytes(s: &str) -> Vec<u8> {
    s.chars().map(|c| c as u32 as u8).collect()
}

/// The name a tick box uses for "ticked".
fn on_state(d: &Document, x: &Dictionary) -> String {
    let n = own(d, x, b"AP").and_then(|a| own(d, a.as_dict().ok()?, b"N")).and_then(|n| n.as_dict().ok());
    let on = n.and_then(|n| n.iter().map(|k| k.0).find(|k| *k != b"Off"));
    on.map_or("Yes".into(), |k| name(k))
}

/// Text size and color commands from the field's default appearance. Size 0 means "make it fit".
fn style(d: &Document, id: ObjectId) -> (f32, String) {
    let da = up(d, id, b"DA").or_else(|| own(d, form(d)?, b"DA")).map(string).unwrap_or_default();
    let w: Vec<&str> = da.split_whitespace().collect();
    let Some(i) = w.iter().position(|w| *w == "Tf").filter(|i| *i >= 2) else { return (0.0, "0 g".into()) };
    let rest = [&w[..i - 2], &w[i + 1..]].concat().join(" ");
    (w[i - 1].parse::<f32>().unwrap_or(0.0).abs(), if rest.is_empty() { "0 g".into() } else { rest })
}

pub fn read(d: &Document) -> HashMap<usize, Vec<Field>> {
    let mut out: HashMap<usize, Vec<Field>> = HashMap::new();
    for (p, page) in edit::pages(d).into_iter().enumerate() {
        let list = d.get_dictionary(page).ok().and_then(|x| own(d, x, b"Annots")).and_then(|a| a.as_array().ok());
        for id in list.into_iter().flatten().filter_map(|a| a.as_reference().ok()) {
            if let Some(f) = field(d, id) {
                out.entry(p).or_default().push(f);
            }
        }
    }
    out
}

fn field(d: &Document, id: ObjectId) -> Option<Field> {
    let x = d.get_dictionary(id).ok()?;
    if own(d, x, b"Subtype")?.as_name().ok()? != b"Widget" {
        return None;
    }
    let (flags, hidden) = (number(d, id, b"Ff"), own(d, x, b"F").and_then(|o| o.as_i64().ok()).unwrap_or(0));
    let bit = |n: u32| flags & (1 << (n - 1)) != 0;
    // Read-only fields, and those not shown on screen.
    if bit(1) || hidden & (2 | 32) != 0 {
        return None;
    }
    let mut value = up(d, id, b"V").map(string).unwrap_or_default();
    let kind = match up(d, id, b"FT")?.as_name().ok()? {
        b"Tx" => {
            let max = Some(number(d, id, b"MaxLen")).filter(|n| *n > 0).map(|n| n as usize);
            Kind::Text { lines: bit(13), max, secret: bit(14) }
        }
        b"Btn" if bit(17) => return None,
        b"Btn" => {
            // The box itself knows best whether it is ticked.
            if let Some(s) = own(d, x, b"AS") {
                value = string(s);
            }
            if bit(16) { Kind::Radio(on_state(d, x)) } else { Kind::Check(on_state(d, x)) }
        }
        b"Ch" => {
            let one = |o: &Object| match direct(d, o) {
                Object::Array(a) if a.len() > 1 => (string(direct(d, &a[0])), string(direct(d, &a[1]))),
                o => (string(o), string(o)),
            };
            Kind::Choice(up(d, id, b"Opt").and_then(|o| o.as_array().ok()).map(|a| a.iter().map(one).collect()).unwrap_or_default())
        }
        b"Sig" if up(d, id, b"V").is_none() => Kind::Sign,
        _ => return None,
    };
    let name = own(d, x, b"TU").or_else(|| up(d, id, b"TU")).or_else(|| up(d, id, b"T")).map(string).unwrap_or_default();
    let r = rect(d, x)?;
    let size = match (style(d, id).0, &kind) {
        (0.0, Kind::Text { lines: true, .. }) => 10.0,
        (0.0, _) => ((r[3] - r[1]) * 0.7).clamp(4.0, 12.0),
        (s, _) => s,
    };
    Some(Field { r, id, kind, value, name, size })
}

fn width(s: &str) -> f32 {
    crate::engine::width(s) as f32
}

fn wrap(s: &str, size: f32, room: f32) -> Vec<String> {
    let mut out = vec![];
    for l in s.split('\n') {
        let mut now = String::new();
        for w in l.split(' ') {
            let next = if now.is_empty() { w.to_string() } else { format!("{now} {w}") };
            if width(&next) * size > room && !now.is_empty() {
                out.push(std::mem::replace(&mut now, w.into()));
            } else {
                now = next;
            }
        }
        out.push(now);
    }
    out
}

/// Write a value into a field, and draw it in every place the field appears.
pub fn fill(d: &mut Document, id: ObjectId, value: &str) -> Res<()> {
    let f = field(d, id).ok_or("This field cannot be filled in.")?;
    // A box without a name of its own belongs to the field above it.
    let x = d.get_dictionary(id).map_err(|e| e.to_string())?;
    let node = if x.has(b"T") { id } else { x.get(b"Parent").ok().and_then(|p| p.as_reference().ok()).unwrap_or(id) };
    let kids: Vec<ObjectId> = d.get_dictionary(node).ok().and_then(|n| own(d, n, b"Kids")).and_then(|k| k.as_array().ok()).map(|k| k.iter().filter_map(|o| o.as_reference().ok()).collect()).unwrap_or_default();
    let mut boxes = if kids.is_empty() { vec![node] } else { kids };
    // Some programs write several fields with one name in place of one field with several boxes.
    let top = |id: ObjectId| d.get_dictionary(id).ok().filter(|x| !x.has(b"Parent")).and_then(|x| own(d, x, b"T")).map(string);
    let mut twins = vec![node];
    if let Some(name) = top(node) {
        let all = edit::pages(d).into_iter().filter_map(|p| own(d, d.get_dictionary(p).ok()?, b"Annots")?.as_array().ok());
        let same: Vec<ObjectId> = all.flatten().filter_map(|a| a.as_reference().ok()).filter(|i| !boxes.contains(i) && top(*i).as_ref() == Some(&name) && up(d, *i, b"FT") == up(d, id, b"FT")).collect();
        twins.extend(&same);
        boxes.extend(same);
    }
    // The value of a tick box is a name of the PDF, and no letter is drawn for it.
    let button = matches!(f.kind, Kind::Check(_) | Kind::Radio(_));
    if let Some(c) = value.chars().find(|c| !button && *c != '\n' && edit::ansi(*c).is_none()) {
        return Err(format!("Folio cannot write “{c}” in a form yet, only Western European letters."));
    }
    let stored = match &f.kind {
        Kind::Check(_) | Kind::Radio(_) => Object::Name(bytes(value)),
        _ => lopdf::text_string(&value.replace('\n', "\r")),
    };
    for b in &boxes {
        match &f.kind {
            Kind::Check(_) | Kind::Radio(_) => {
                let x = d.get_dictionary(*b).map_err(|e| e.to_string())?;
                let on = on_state(d, x);
                let bare = own(d, x, b"AP").and_then(|a| own(d, a.as_dict().ok()?, b"N")).and_then(|n| own(d, n.as_dict().ok()?, &bytes(&on))).is_none_or(|n| n.as_stream().is_err());
                if bare {
                    let round = matches!(f.kind, Kind::Radio(_));
                    let (a, z) = (draw(d, *b, &tick(d, *b, round))?, draw(d, *b, "")?);
                    d.get_dictionary_mut(*b).map_err(|e| e.to_string())?.set("AP", dictionary! { "N" => Dictionary::from_iter([(bytes(&on), Object::from(a)), (b"Off".to_vec(), z.into())]) });
                }
                let state = if on == value { value } else { "Off" };
                d.get_dictionary_mut(*b).map_err(|e| e.to_string())?.set("AS", Object::Name(bytes(state)));
            }
            _ => {
                let c = written(d, *b, &f, value);
                let ap = draw(d, *b, &c)?;
                d.get_dictionary_mut(*b).map_err(|e| e.to_string())?.set("AP", dictionary! { "N" => ap });
            }
        }
        if !twins.contains(b) {
            d.get_dictionary_mut(*b).map_err(|e| e.to_string())?.remove(b"V");
        }
    }
    for t in twins {
        let n = d.get_dictionary_mut(t).map_err(|e| e.to_string())?;
        n.set("V", stored.clone());
        n.remove(b"RV");
        if let Kind::Choice(o) = &f.kind {
            match o.iter().position(|o| o.0 == value) {
                Some(i) => n.set("I", vec![Object::from(i as i64)]),
                None => _ = n.remove(b"I"),
            }
        }
    }
    // An XFA copy of the form would still hold the old values, and some viewers prefer it.
    let at = d.catalog().ok().and_then(|c| c.get(b"AcroForm").ok()).and_then(|o| o.as_reference().ok());
    let form = match at {
        Some(r) => d.get_dictionary_mut(r).ok(),
        None => d.catalog_mut().ok().and_then(|c| c.get_mut(b"AcroForm").ok()).and_then(|o| o.as_dict_mut().ok()),
    };
    if let Some(f) = form {
        f.remove(b"XFA");
    }
    Ok(())
}

/// Width and height of a box as its text runs, and how far it is turned.
fn shape(d: &Document, id: ObjectId) -> ([f32; 2], i64) {
    let x = d.get_dictionary(id).ok();
    let r = x.and_then(|x| rect(d, x)).unwrap_or_default();
    let turn = x.and_then(|x| own(d, own(d, x, b"MK")?.as_dict().ok()?, b"R")).and_then(|o| o.as_i64().ok()).unwrap_or(0).rem_euclid(360);
    let (w, h) = (r[2] - r[0], r[3] - r[1]);
    (if turn % 180 == 90 { [h, w] } else { [w, h] }, turn)
}

fn tick(d: &Document, id: ObjectId, round: bool) -> String {
    let [w, h] = shape(d, id).0;
    let s = w.min(h);
    if round {
        // A circle from four curves.
        let (x, y, r) = (w / 2.0, h / 2.0, s * 0.25);
        let k = r * 0.5523;
        return format!(
            "0 g {} {y} m {} {} {} {} {x} {} c {} {} {} {} {} {y} c {} {} {} {} {x} {} c {} {} {} {} {} {y} c f",
            x + r, x + r, y + k, x + k, y + r, y + r, x - k, y + r, x - r, y + k, x - r, x - r, y - k, x - k, y - r, y - r, x + k, y - r, x + r, y - k, x + r
        );
    }
    let at = |x: f32, y: f32| format!("{:.2} {:.2}", w / 2.0 + (x - 0.5) * s, h / 2.0 + (y - 0.5) * s);
    format!("0 G {:.2} w 1 J 1 j {} m {} l {} l S", s * 0.11, at(0.22, 0.5), at(0.42, 0.26), at(0.78, 0.76))
}

/// The commands that draw a value.
fn written(d: &Document, id: ObjectId, f: &Field, value: &str) -> String {
    let [w, h] = shape(d, id).0;
    let (set, color) = style(d, id);
    let pad = 2.0;
    let room = (w - 2.0 * pad).max(1.0);
    let comb = matches!(f.kind, Kind::Text { max: Some(_), .. }) && number(d, id, b"Ff") & (1 << 24) != 0;
    let list = matches!(f.kind, Kind::Choice(_)) && number(d, id, b"Ff") & (1 << 17) == 0;
    let (mut size, lines, mut y);
    let mut extra = String::new();
    match &f.kind {
        Kind::Choice(o) if list => {
            size = if set > 0.0 { set } else { 10.0 };
            y = h - pad - size * 0.85;
            // Scroll so that the chosen line is in view.
            let fit = ((h - 2.0 * pad) / (size * 1.2)).floor().max(1.0) as usize;
            let at = o.iter().position(|o| o.0 == value);
            let skip = at.map_or(0, |i| (i + 1).saturating_sub(fit));
            if let Some(i) = at {
                extra = format!("0.75 0.9 0.84 rg 1 {:.2} {:.2} {:.2} re f ", h - pad - (i - skip + 1) as f32 * size * 1.2, w - 2.0, size * 1.2);
            }
            lines = o.iter().skip(skip).map(|o| o.1.clone()).collect::<Vec<_>>();
        }
        Kind::Text { lines: true, .. } => {
            size = if set > 0.0 { set } else { 10.0 };
            while set == 0.0 && size > 4.0 && wrap(value, size, room).len() as f32 * size * 1.2 > h - 2.0 * pad {
                size -= 0.5;
            }
            lines = wrap(value, size, room);
            y = h - pad - size * 0.95;
        }
        k => {
            let shown = match k {
                Kind::Choice(o) => o.iter().find(|o| o.0 == value).map_or(value.to_string(), |o| o.1.clone()),
                Kind::Text { secret: true, .. } => "*".repeat(value.chars().count()),
                _ => value.replace('\n', " "),
            };
            size = if set > 0.0 { set } else { (h * 0.7).clamp(4.0, 12.0) };
            if set == 0.0 && !comb {
                size = size.min(room / width(&shown).max(0.01)).max(3.0);
            }
            y = (h - size * 0.72) / 2.0;
            lines = vec![shown];
        }
    }
    let code = |s: &str| s.chars().map(|c| format!("{:02x}", edit::ansi(c).unwrap_or(b'?'))).collect::<String>();
    let mut c = format!("/Tx BMC q {extra}1 1 {:.2} {:.2} re W n BT /FolioF {size:.2} Tf {color} ", (w - 2.0).max(1.0), (h - 2.0).max(1.0));
    if comb && let Kind::Text { max: Some(m), .. } = f.kind {
        let step = w / m as f32;
        for (i, ch) in lines[0].chars().enumerate() {
            let s = ch.to_string();
            c += &format!("1 0 0 1 {:.2} {y:.2} Tm <{}> Tj ", step * (i as f32 + 0.5) - width(&s) * size / 2.0, code(&s));
        }
    } else {
        for l in &lines {
            let free = (room - width(l) * size).max(0.0);
            let x = pad + match number(d, id, b"Q") { 1 => free / 2.0, 2 => free, _ => 0.0 };
            c += &format!("1 0 0 1 {x:.2} {y:.2} Tm <{}> Tj ", code(l));
            y -= size * 1.2;
        }
    }
    c + "ET Q EMC"
}

/// Make an appearance with the box's own background and border.
fn draw(d: &mut Document, id: ObjectId, inside: &str) -> Res<Object> {
    let ([w, h], turn) = shape(d, id);
    let x = d.get_dictionary(id).map_err(|e| e.to_string())?;
    let mk = own(d, x, b"MK").and_then(|m| m.as_dict().ok());
    let color = |k: &[u8], ops: [&str; 3]| {
        let v: Vec<f32> = own(d, mk?, k)?.as_array().ok()?.iter().filter_map(|o| o.as_float().ok()).collect();
        let op = match v.len() { 1 => ops[0], 3 => ops[1], 4 => ops[2], _ => return None };
        Some(v.iter().map(|v| format!("{v} ")).collect::<String>() + op)
    };
    let line = own(d, x, b"BS").and_then(|b| own(d, b.as_dict().ok()?, b"W")).and_then(|w| w.as_float().ok()).unwrap_or(1.0);
    let mut c = String::new();
    if let Some(bg) = color(b"BG", ["g", "rg", "k"]) {
        c += &format!("q {bg} 0 0 {w:.2} {h:.2} re f Q ");
    }
    if let Some(bc) = color(b"BC", ["G", "RG", "K"]).filter(|_| line > 0.0) {
        c += &format!("q {bc} {line} w {0:.2} {0:.2} {1:.2} {2:.2} re S Q ", line / 2.0, w - line, h - line);
    }
    c += inside;
    let m: [f32; 6] = match turn {
        90 => [0.0, 1.0, -1.0, 0.0, h, 0.0],
        180 => [-1.0, 0.0, 0.0, -1.0, w, h],
        270 => [0.0, -1.0, 1.0, 0.0, 0.0, w],
        _ => [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
    };
    let s = Stream::new(
        dictionary! {
            "Type" => "XObject", "Subtype" => "Form", "BBox" => vec![0.into(), 0.into(), w.into(), h.into()],
            "Matrix" => m.map(Object::from).to_vec(),
            "Resources" => dictionary! { "Font" => dictionary! { "FolioF" => dictionary! {
                "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica", "Encoding" => "WinAnsiEncoding" } } },
        },
        c.into_bytes(),
    );
    Ok(d.add_object(s).into())
}

/// Store a picture with its clear parts.
pub fn picture(d: &mut Document, img: &image::RgbaImage) -> ObjectId {
    let (w, h) = img.dimensions();
    let layer = |space: &str, data: Vec<u8>| {
        let mut s = Stream::new(dictionary! { "Type" => "XObject", "Subtype" => "Image", "Width" => w as i64, "Height" => h as i64, "ColorSpace" => space, "BitsPerComponent" => 8 }, data);
        let _ = s.compress();
        s
    };
    let mask = d.add_object(layer("DeviceGray", img.pixels().map(|p| p[3]).collect()));
    let mut s = layer("DeviceRGB", img.pixels().flat_map(|p| [p[0], p[1], p[2]]).collect());
    s.dict.set("SMask", mask);
    d.add_object(s)
}

/// Add a picture as a stamp. `r` is its place on screen, and `rgba` has straight alpha.
pub fn stamp(d: &mut Document, page: usize, to_screen: hayro::kurbo::Affine, r: [f32; 4], img: &image::RgbaImage) -> Res<()> {
    let id = edit::page(d, page)?;
    let inv = to_screen.inverse();
    let pt = |x: f32, y: f32| inv * hayro::kurbo::Point::new(x as f64, y as f64);
    let (o, a, b, e) = (pt(r[0], r[3]), pt(r[2], r[3]), pt(r[0], r[1]), pt(r[2], r[1]));
    let xs = [o.x, a.x, b.x, e.x];
    let ys = [o.y, a.y, b.y, e.y];
    let edge = |v: [f64; 4]| (v.into_iter().fold(f64::MAX, f64::min) as f32, v.into_iter().fold(f64::MIN, f64::max) as f32);
    let ((x0, x1), (y0, y1)) = (edge(xs), edge(ys));
    let pic = picture(d, img);
    let rect: Vec<Object> = [x0, y0, x1, y1].map(Object::from).to_vec();
    let ap = d.add_object(Stream::new(
        dictionary! { "Type" => "XObject", "Subtype" => "Form", "BBox" => rect.clone(), "Resources" => dictionary! { "XObject" => dictionary! { "P" => pic } } },
        format!("q {:.4} {:.4} {:.4} {:.4} {:.4} {:.4} cm /P Do Q", a.x - o.x, a.y - o.y, b.x - o.x, b.y - o.y, o.x, o.y).into_bytes(),
    ));
    let x = d.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "Stamp", "Rect" => rect, "F" => 4, "P" => id,
        "Contents" => Object::String(b"Signature".to_vec(), StringFormat::Literal), "AP" => dictionary! { "N" => ap },
    });
    let mut list = d.get_dictionary(id).ok().and_then(|p| own(d, p, b"Annots")).and_then(|a| a.as_array().ok()).cloned().unwrap_or_default();
    list.push(x.into());
    d.get_dictionary_mut(id).map_err(|e| e.to_string())?.set("Annots", list);
    Ok(())
}
