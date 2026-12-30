//! Page and annotation edits, written into the PDF with lopdf.
use hayro::kurbo::{Affine, Point};
use lopdf::{Dictionary, Document, Object, ObjectId, Stream, dictionary};

pub type Res<T> = Result<T, String>;
fn e<E: std::fmt::Display>(x: E) -> String {
    x.to_string()
}

pub fn load(bytes: &[u8]) -> Res<Document> {
    let d = Document::load_mem(bytes).map_err(e)?;
    if d.is_encrypted() || d.trailer.get(b"Encrypt").is_ok() {
        return Err("This PDF is protected, so it can be read but not edited.".into());
    }
    Ok(d)
}

pub fn save(d: &mut Document) -> Res<Vec<u8>> {
    let mut v = Vec::new();
    d.save_to(&mut v).map_err(e)?;
    Ok(v)
}

pub fn pages(d: &Document) -> Vec<ObjectId> {
    d.get_pages().into_values().collect()
}

pub fn page(d: &Document, n: usize) -> Res<ObjectId> {
    pages(d).get(n).copied().ok_or_else(|| "Page not found".into())
}

/// Look up a page attribute, following inheritance through the page tree.
pub fn inherited(d: &Document, mut id: ObjectId, key: &[u8]) -> Option<Object> {
    for _ in 0..64 {
        let dict = d.get_dictionary(id).ok()?;
        if let Ok(v) = dict.get(key) {
            return Some(v.clone());
        }
        id = dict.get(b"Parent").ok()?.as_reference().ok()?;
    }
    None
}

/// Copy inherited attributes onto each page so it can move to another parent.
fn flatten(d: &mut Document, ids: &[ObjectId]) {
    for &id in ids {
        for key in ["Resources", "MediaBox", "CropBox", "Rotate"] {
            if let Some(v) = inherited(d, id, key.as_bytes()) {
                if let Ok(p) = d.get_dictionary_mut(id) {
                    p.set(key, v);
                }
            }
        }
    }
}

/// Make `order` the complete list of pages.
fn rebuild(d: &mut Document, order: &[ObjectId]) -> Res<()> {
    flatten(d, order);
    let root = d.catalog().map_err(e)?.get(b"Pages").and_then(|o| o.as_reference()).map_err(e)?;
    for &id in order {
        d.get_dictionary_mut(id).map_err(e)?.set("Parent", root);
    }
    let kids: Vec<Object> = order.iter().map(|&i| i.into()).collect();
    let r = d.get_dictionary_mut(root).map_err(e)?;
    r.set("Count", kids.len() as i64);
    r.set("Kids", kids);
    Ok(())
}

pub fn rotate(d: &mut Document, n: usize, by: i64) -> Res<()> {
    let id = page(d, n)?;
    let cur = inherited(d, id, b"Rotate").and_then(|o| o.as_i64().ok()).unwrap_or(0);
    d.get_dictionary_mut(id).map_err(e)?.set("Rotate", (cur + by).rem_euclid(360));
    Ok(())
}

pub fn delete(d: &mut Document, n: usize) -> Res<()> {
    let mut p = pages(d);
    if p.len() < 2 || n >= p.len() {
        return Err("A PDF needs at least one page.".into());
    }
    p.remove(n);
    rebuild(d, &p)
}

pub fn move_page(d: &mut Document, from: usize, to: usize) -> Res<()> {
    let mut p = pages(d);
    if from >= p.len() || to >= p.len() {
        return Err("Page not found".into());
    }
    let x = p.remove(from);
    p.insert(to, x);
    rebuild(d, &p)
}

pub fn insert(d: &mut Document, after: usize, other: &[u8]) -> Res<usize> {
    let mut o = load(other)?;
    o.renumber_objects_with(d.max_id + 1);
    let new = pages(&o);
    flatten(&mut o, &new);
    d.max_id = d.max_id.max(o.max_id);
    d.objects.extend(o.objects);
    let mut p = pages(d);
    let at = (after + 1).min(p.len());
    p.splice(at..at, new.iter().copied());
    rebuild(d, &p)?;
    Ok(new.len())
}

pub fn extract(d: &Document, wanted: &[usize]) -> Res<Vec<u8>> {
    let mut c = d.clone();
    let mut ids = vec![];
    for &n in wanted {
        let id = page(&c, n)?;
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    rebuild(&mut c, &ids)?;
    if let Ok(cat) = c.catalog_mut() {
        for k in [&b"Outlines"[..], b"AcroForm", b"StructTreeRoot", b"Names", b"Dests"] {
            cat.remove(k);
        }
    }
    c.prune_objects();
    save(&mut c)
}

pub enum Mark {
    /// Rectangles as [x0, y0, x1, y1] in on-screen page points.
    Highlight(Vec<[f32; 4]>),
    Pen(Vec<[f32; 2]>, f32),
    Rect([f32; 4], f32),
    Cover([f32; 4]),
    Text([f32; 2], String, f32),
    Underline(Vec<[f32; 4]>),
    Strike(Vec<[f32; 4]>),
    /// A sticky note with its top left corner here.
    Note([f32; 2], String),
    /// The middle of the stamp, its word, and a small line below it.
    Stamp([f32; 2], String, String),
    /// A measured line and its length in words.
    Distance([f32; 2], [f32; 2], String),
    /// A measured outline and its size in words.
    Area(Vec<[f32; 2]>, String),
}

/// Add recognized words as invisible text, so a scan can be searched and copied.
/// Returns how many characters the text layer could not store.
pub fn text_layer(d: &mut Document, n: usize, to_screen: Affine, words: &[crate::ocr::Word]) -> Res<usize> {
    let id = page(d, n)?;
    let inv = to_screen.inverse();
    let pt = |x: f32, y: f32| inv * Point::new(x as f64, y as f64);
    let o = pt(0.0, 0.0);
    let mut lost = 0;
    // Close the state saved in front of the old content, whatever that content left behind.
    let mut c = b"\nQ q BT 3 Tr ".to_vec();
    for w in words {
        let code = escape(&w.s);
        lost += code.iter().filter(|b| **b == b'?').count() - w.s.matches('?').count();
        let natural = crate::engine::width(&w.s) as f32 * w.size;
        let (dx, dy) = (w.to[0] - w.from[0], w.to[1] - w.from[1]);
        let long = dx.hypot(dy);
        if natural <= 0.0 || w.size <= 0.0 || long <= 0.0 {
            continue;
        }
        let (dx, dy) = (dx / long, dy / long);
        let (u, v) = (pt(dx, dy) - o, pt(dy, -dx) - o);
        let p = pt(w.from[0], w.from[1]);
        let stretch = (long / natural * 100.0).clamp(10.0, 400.0);
        c.extend(
            format!(
                "/FolioOcr {:.2} Tf {stretch:.1} Tz {:.4} {:.4} {:.4} {:.4} {:.2} {:.2} Tm (",
                w.size, u.x, u.y, v.x, v.y, p.x, p.y
            )
            .bytes(),
        );
        c.extend(code);
        c.extend(b" ) Tj ");
    }
    c.extend(b"ET Q");

    let resolve = |d: &Document, o: Option<Object>| match o {
        Some(Object::Dictionary(x)) => x,
        Some(Object::Reference(r)) => d.get_dictionary(r).cloned().unwrap_or_default(),
        _ => Dictionary::new(),
    };
    let mut res = resolve(d, inherited(d, id, b"Resources"));
    let mut fonts = resolve(d, res.get(b"Font").ok().cloned());
    fonts.set(
        "FolioOcr",
        dictionary! { "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica", "Encoding" => "WinAnsiEncoding" },
    );
    res.set("Font", fonts);
    let mut all: Vec<Object> = vec![d.add_object(Stream::new(dictionary! {}, b"q\n".to_vec())).into()];
    all.extend(d.get_page_contents(id).into_iter().map(Object::from));
    all.push(d.add_object(Stream::new(dictionary! {}, c)).into());
    let p = d.get_dictionary_mut(id).map_err(e)?;
    p.set("Resources", res);
    p.set("Contents", all);
    Ok(lost)
}

/// One of the fonts every PDF program has.
pub fn helvetica(kind: &str) -> Dictionary {
    dictionary! { "Type" => "Font", "Subtype" => "Type1", "BaseFont" => format!("Helvetica{kind}").as_str(), "Encoding" => "WinAnsiEncoding" }
}

/// The byte of a character in the Windows Western European set.
pub fn ansi(c: char) -> Option<u8> {
    Some(match c {
            '€' => 0x80,
            '…' => 0x85,
            '‘' => 0x91,
            '’' => 0x92,
            '“' => 0x93,
            '”' => 0x94,
            '•' => 0x95,
            '–' => 0x96,
            '—' => 0x97,
            '™' => 0x99,
            c if (32..127).contains(&(c as u32)) || (160..256).contains(&(c as u32)) => c as u32 as u8,
            _ => return None,
    })
}

pub fn escape(s: &str) -> Vec<u8> {
    let mut v = Vec::new();
    for c in s.chars() {
        let b = ansi(c).unwrap_or(b'?');
        if matches!(b, b'(' | b')' | b'\\') {
            v.push(b'\\');
        }
        v.push(b);
    }
    v
}

/// Add a mark as a standard annotation with its own appearance stream.
/// `to_screen` is the page's PDF-to-screen transform.
pub fn mark(d: &mut Document, n: usize, to_screen: Affine, m: &Mark, col: [f32; 3]) -> Res<()> {
    let id = page(d, n)?;
    let inv = to_screen.inverse();
    let pt = |x: f32, y: f32| inv * Point::new(x as f64, y as f64);
    let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
    let mut grow = |p: Point, pad: f64| {
        x0 = x0.min(p.x - pad);
        y0 = y0.min(p.y - pad);
        x1 = x1.max(p.x + pad);
        y1 = y1.max(p.y + pad);
    };
    let [r, g, b] = col;
    let mut c: Vec<u8> = Vec::new();
    let mut extra = Dictionary::new();
    let quad = |q: &[f32; 4]| [pt(q[0], q[1]), pt(q[2], q[1]), pt(q[0], q[3]), pt(q[2], q[3])];
    let path = |q: &[Point; 4]| {
        format!(
            "{:.2} {:.2} m {:.2} {:.2} l {:.2} {:.2} l {:.2} {:.2} l h ",
            q[0].x, q[0].y, q[1].x, q[1].y, q[3].x, q[3].y, q[2].x, q[2].y
        )
    };
    // Text that reads level on the screen, whatever the rotation of the page.
    let o = pt(0.0, 0.0);
    let (u, v) = (pt(1.0, 0.0) - o, pt(0.0, -1.0) - o);
    let words = |x: f32, y: f32, font: &str, size: f32, s: &str| {
        let p = pt(x, y);
        let mut c = format!("BT /{font} {size:.2} Tf {:.4} {:.4} {:.4} {:.4} {:.2} {:.2} Tm (", u.x, u.y, v.x, v.y, p.x, p.y).into_bytes();
        c.extend(escape(s));
        c.extend(b") Tj ET ");
        c
    };
    // A label on a white plate with its middle here, and the plate's corners.
    let label = |x: f32, y: f32, s: &str| {
        let (size, w) = (9.0f32, crate::engine::width(s) as f32 * 9.0);
        let plate = quad(&[x - w / 2.0 - 3.0, y - size * 0.7, x + w / 2.0 + 3.0, y + size * 0.7]);
        let mut c = format!("1 1 1 rg {}f {r} {g} {b} rg ", path(&plate)).into_bytes();
        c.extend(words(x - w / 2.0, y + size * 0.34, "F", size, s));
        (c, plate)
    };
    let subtype = match m {
        Mark::Underline(rs) | Mark::Strike(rs) => {
            let under = matches!(m, Mark::Underline(_));
            let mut qp: Vec<Object> = vec![];
            for q in rs {
                let h = q[3] - q[1];
                let y = if under { q[3] - h * 0.08 } else { q[1] + h * 0.56 };
                let w = (h * 0.06).clamp(0.5, 3.0);
                let (a, z) = (pt(q[0], y), pt(q[2], y));
                c.extend(format!("{r} {g} {b} RG {w:.2} w {:.2} {:.2} m {:.2} {:.2} l S ", a.x, a.y, z.x, z.y).bytes());
                let q = quad(q);
                q.iter().for_each(|p| grow(*p, w as f64));
                qp.extend(q.iter().flat_map(|p| [(p.x as f32).into(), (p.y as f32).into()]));
            }
            extra.set("QuadPoints", qp);
            if under { "Underline" } else { "StrikeOut" }
        }
        Mark::Note(at, s) => {
            let [x, y] = *at;
            quad(&[x, y, x + 20.0, y + 20.0]).iter().for_each(|p| grow(*p, 0.0));
            let p = |x1: f32, y1: f32| { let p = pt(x + x1, y + y1); format!("{:.2} {:.2}", p.x, p.y) };
            c.extend(format!("{r} {g} {b} rg 0.25 0.25 0.25 RG 0.8 w 1 j {} m {} l {} l {} l {} l {} l {} l b ", p(1.5, 2.0), p(18.5, 2.0), p(18.5, 14.0), p(10.0, 14.0), p(6.0, 18.5), p(6.0, 14.0), p(1.5, 14.0)).bytes());
            c.extend(format!("{} m {} l {} m {} l S", p(5.0, 6.0), p(15.0, 6.0), p(5.0, 10.0), p(12.0, 10.0)).bytes());
            extra.set("Contents", lopdf::text_string(s));
            extra.set("Name", "Comment");
            "Text"
        }
        Mark::Stamp(at, s, below) => {
            let (size, small) = (20.0f32, 9.0f32);
            // Bold letters are a little wider than the usual ones.
            let (w1, w2) = (crate::engine::width(s) as f32 * size * 1.07, crate::engine::width(below) as f32 * small);
            let (w, h) = (w1.max(w2) + 20.0, if below.is_empty() { 32.0 } else { 44.0 });
            let (x, y) = (at[0] - w / 2.0, at[1] - h / 2.0);
            let q = quad(&[x + 1.5, y + 1.5, x + w - 1.5, y + h - 1.5]);
            quad(&[x, y, x + w, y + h]).iter().for_each(|p| grow(*p, 0.0));
            c.extend(format!("{r} {g} {b} RG {r} {g} {b} rg 2.4 w 1 j {}S ", path(&q)).bytes());
            c.extend(words(at[0] - w1 / 2.0, y + 23.5, "B", size, s));
            if !below.is_empty() { c.extend(words(at[0] - w2 / 2.0, y + 36.5, "F", small, below)); }
            extra.set("Contents", lopdf::text_string(&format!("{s} {below}").trim_end().to_string()));
            "Stamp"
        }
        Mark::Distance(a, z, s) => {
            let (x, y) = (z[0] - a[0], z[1] - a[1]);
            let long = x.hypot(y).max(0.01);
            // Short bars across both ends.
            let (nx, ny) = (-y / long * 5.0, x / long * 5.0);
            c.extend(format!("{r} {g} {b} RG 1.2 w ").bytes());
            for (p, q) in [(*a, *z), ([a[0] - nx, a[1] - ny], [a[0] + nx, a[1] + ny]), ([z[0] - nx, z[1] - ny], [z[0] + nx, z[1] + ny])] {
                let (p, q) = (pt(p[0], p[1]), pt(q[0], q[1]));
                grow(p, 1.0);
                grow(q, 1.0);
                c.extend(format!("{:.2} {:.2} m {:.2} {:.2} l S ", p.x, p.y, q.x, q.y).bytes());
            }
            let (l, plate) = label((a[0] + z[0]) / 2.0, (a[1] + z[1]) / 2.0, s);
            c.extend(l);
            plate.iter().for_each(|p| grow(*p, 0.5));
            let (p, q) = (pt(a[0], a[1]), pt(z[0], z[1]));
            extra.set("L", [p.x, p.y, q.x, q.y].map(|v| Object::from(v as f32)).to_vec());
            extra.set("LE", vec![Object::from("Butt"), Object::from("Butt")]);
            extra.set("IT", "LineDimension");
            extra.set("Contents", lopdf::text_string(s));
            "Line"
        }
        Mark::Area(ps, s) => {
            if ps.len() < 3 { return Err("An area needs three points or more.".into()); }
            c.extend(format!("{r} {g} {b} RG 1.2 w 1 j ").bytes());
            let mut all: Vec<Object> = vec![];
            for (i, p) in ps.iter().enumerate() {
                let p = pt(p[0], p[1]);
                grow(p, 1.5);
                c.extend(format!("{:.2} {:.2} {} ", p.x, p.y, if i == 0 { "m" } else { "l" }).bytes());
                all.extend([Object::from(p.x as f32), Object::from(p.y as f32)]);
            }
            c.extend(b"s ");
            let n = ps.len() as f32;
            let (l, plate) = label(ps.iter().map(|p| p[0]).sum::<f32>() / n, ps.iter().map(|p| p[1]).sum::<f32>() / n, s);
            c.extend(l);
            plate.iter().for_each(|p| grow(*p, 0.5));
            extra.set("Vertices", all);
            extra.set("IT", "PolygonDimension");
            extra.set("Contents", lopdf::text_string(s));
            "Polygon"
        }
        Mark::Highlight(rs) => {
            c.extend(format!("/G gs {r} {g} {b} rg ").bytes());
            let mut qp: Vec<Object> = vec![];
            for q in rs {
                let q = quad(q);
                q.iter().for_each(|p| grow(*p, 0.0));
                c.extend(path(&q).bytes());
                c.extend(b"f ");
                qp.extend(q.iter().flat_map(|p| [(p.x as f32).into(), (p.y as f32).into()]));
            }
            extra.set("QuadPoints", qp);
            "Highlight"
        }
        Mark::Pen(ps, w) => {
            c.extend(format!("{r} {g} {b} RG {w} w 1 J 1 j ").bytes());
            let mut ink: Vec<Object> = vec![];
            for (i, p) in ps.iter().enumerate() {
                let p = pt(p[0], p[1]);
                grow(p, *w as f64);
                c.extend(format!("{:.2} {:.2} {} ", p.x, p.y, if i == 0 { "m" } else { "l" }).bytes());
                ink.extend([Object::from(p.x as f32), Object::from(p.y as f32)]);
            }
            c.extend(b"S");
            extra.set("InkList", vec![Object::Array(ink)]);
            "Ink"
        }
        Mark::Rect(q, w) => {
            let q = quad(q);
            q.iter().for_each(|p| grow(*p, *w as f64));
            c.extend(format!("{r} {g} {b} RG {w} w {}S", path(&q)).bytes());
            "Square"
        }
        Mark::Cover(q) => {
            let q = quad(q);
            q.iter().for_each(|p| grow(*p, 0.0));
            c.extend(format!("1 1 1 rg {}f", path(&q)).bytes());
            "Square"
        }
        Mark::Text(at, s, size) => {
            c.extend(format!("BT /F {size} Tf {r} {g} {b} rg ").bytes());
            for (i, line) in s.lines().enumerate() {
                let y = at[1] + size * (1.0 + 1.2 * i as f32);
                let p = pt(at[0], y);
                grow(pt(at[0], y - size), 1.0);
                grow(pt(at[0] + crate::engine::width(line) as f32 * size * 1.05, y + size * 0.3), 1.0);
                c.extend(
                    format!("{:.4} {:.4} {:.4} {:.4} {:.2} {:.2} Tm (", u.x, u.y, v.x, v.y, p.x, p.y).bytes(),
                );
                c.extend(escape(line));
                c.extend(b") Tj ");
            }
            c.extend(b"ET");
            extra.set("DA", Object::string_literal(format!("/Helv {size} Tf {r} {g} {b} rg")));
            extra.set("Contents", lopdf::text_string(s));
            "FreeText"
        }
    };
    if x0 > x1 {
        return Err("Nothing to add".into());
    }
    let rect: Vec<Object> = [x0, y0, x1, y1].iter().map(|v| (*v as f32).into()).collect();
    let ap = d.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject", "Subtype" => "Form", "BBox" => rect.clone(),
            "Resources" => dictionary! {
                "ExtGState" => dictionary! { "G" => dictionary! { "BM" => "Multiply" } },
                "Font" => dictionary! { "F" => helvetica(""), "B" => helvetica("-Bold") },
            },
        },
        c,
    ));
    let mut a = dictionary! {
        "Type" => "Annot", "Subtype" => subtype, "Rect" => rect, "F" => 4,
        "P" => id, "C" => vec![r.into(), g.into(), b.into()],
        "AP" => dictionary! { "N" => ap },
    };
    a.extend(&extra);
    let a = d.add_object(a);
    let mut list = match d.get_dictionary(id).map_err(e)?.get(b"Annots") {
        Ok(Object::Array(v)) => v.clone(),
        Ok(Object::Reference(r)) => {
            d.get_object(*r).and_then(|o| o.as_array()).cloned().unwrap_or_default()
        }
        _ => vec![],
    };
    list.push(a.into());
    d.get_dictionary_mut(id).map_err(e)?.set("Annots", list);
    Ok(())
}
