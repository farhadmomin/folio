//! Take content out of a PDF for good.
//!
//! Letters, drawings and pictures under a mark are removed from the page's own commands. The result is read
//! and drawn again to check it. A page that cannot be cleaned this way becomes a picture with the marked
//! areas blacked out, so nothing under a mark can stay behind.
use crate::edit::{self, Res};
use crate::engine;
use crate::retype::{Item, Sheet, Show, Tok, Words, direct, get, num, sub};
use hayro::kurbo::{Affine, Point, Rect};
use lopdf::{Dictionary, Document, Object, ObjectId, Stream, dictionary};
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::sync::Arc;

#[derive(Default, Debug)]
pub struct Report {
    /// Pages that became pictures, counted from 0.
    pub pictures: Vec<usize>,
    /// Pages where some of the removed text can still be read.
    pub again: Vec<usize>,
    /// Notes, links and form fields that were removed.
    pub notes: usize,
    pub attachments: bool,
    /// A picture that was covered is drawn somewhere else too, and is whole there.
    pub shared: bool,
}

type Fix = (Range<usize>, String);

fn e<E: std::fmt::Display>(x: E) -> String {
    x.to_string()
}

fn rect(r: [f32; 4]) -> Rect {
    Rect::new(r[0] as f64, r[1] as f64, r[2] as f64, r[3] as f64)
}

fn meets(a: Rect, b: Rect) -> bool {
    a.x0 < b.x1 && b.x0 < a.x1 && a.y0 < b.y1 && b.y0 < a.y1
}

fn holds(a: Rect, b: Rect) -> bool {
    let a = a.inflate(0.5, 0.5);
    b.x0 >= a.x0 && b.x1 <= a.x1 && b.y0 >= a.y0 && b.y1 <= a.y1
}

/// A letter goes if a mark covers a real part of it, not just its edge.
fn hit(g: &engine::Glyph, width: f64, marks: &[Rect]) -> bool {
    if g.along.hypot() == 0.0 || g.up.hypot() == 0.0 {
        return marks.iter().any(|m| m.contains(g.at));
    }
    let (a, b) = (g.at + g.up * 0.75, g.at - g.up * 0.2 + g.along.normalize() * width.max(0.5));
    let r = Rect::from_points(a, b);
    marks.iter().any(|m| {
        let i = r.intersect(*m);
        i.width() > r.width() * 0.15 && i.height() > r.height() * 0.15
    })
}

/// Remove everything under the marks. Marks are given per page in page points, origin top left.
pub fn redact(bytes: &Arc<Vec<u8>>, marks: &[(usize, [f32; 4])]) -> Res<(Vec<u8>, Report)> {
    let mut d = edit::load(bytes)?;
    let info = engine::page_info(bytes)?;
    let mut rep = Report::default();
    let mut by_page: std::collections::BTreeMap<usize, Vec<Rect>> = Default::default();
    for (p, r) in marks {
        by_page.entry(*p).or_default().push(rect(*r));
    }
    let mut words: Vec<String> = vec![];
    // Pictures and forms that were replaced, so their old versions must not stay in the file.
    let mut old: HashSet<ObjectId> = HashSet::new();
    let ids = edit::pages(&d);
    for (p, m) in &by_page {
        let (Some(&([w, h], tf)), Some(&id)) = (info.get(*p), ids.get(*p)) else { return Err("Page not found".into()) };
        rep.notes += notes(&mut d, id, tf, m)?;
        // The page is read without its notes, which are dealt with above.
        let sheet = crate::retype::sheet(&d, bytes, *p)?;
        let gone: HashSet<usize> = (0..sheet.glyphs.len()).filter(|i| hit(&sheet.glyphs[*i], sheet.width(*i), m)).collect();
        words.extend(phrases(&sheet, &gone));
        let mut trial = d.clone();
        let mut used = HashSet::new();
        let done = clean(&mut trial, id, &sheet, &gone, tf, m, &mut used).and_then(|_| check(&d, &mut trial, id, *p, &sheet, &gone, m));
        match done {
            Ok(()) => {
                d = trial;
                old.extend(used);
            }
            Err(_why) => {
                #[cfg(test)]
                println!("page {} becomes a picture: {_why}", p + 1);
                // What the old page used may be drawn from its shared resources.
                old.extend(drawn(&sheet, &d));
                picture_page(&mut d, id, *p, [w, h], tf, &sheet, &gone, m)?;
                rep.pictures.push(*p);
            }
        }
        boxes(&mut d, id, tf, m)?;
        let page = d.get_dictionary_mut(id).map_err(e)?;
        for k in ["Thumb", "PieceInfo", "Metadata", "LastModified"] {
            page.remove(k.as_bytes());
        }
    }
    let on: HashSet<ObjectId> = by_page.keys().map(|p| ids[*p]).collect();
    other_copies(&mut d, &on, &words);
    d.prune_objects();
    old.retain(|i| d.objects.contains_key(i));
    if !old.is_empty() {
        unshare(&mut d, &old)?;
        d.prune_objects();
        rep.shared = old.iter().any(|i| d.objects.contains_key(i));
    }
    rep.attachments = d.catalog().ok().is_some_and(|c| sub(&d, c, b"Names").has(b"EmbeddedFiles"));
    let out = Arc::new(edit::save(&mut d)?);
    // The last word: read the finished file.
    let pdf = engine::open(&out)?;
    for (p, page) in pdf.pages().iter().enumerate() {
        if let Some(m) = by_page.get(&p)
            && engine::glyphs(page).iter().any(|g| !g.s.trim().is_empty() && hit(g, engine::width(&g.s) * g.up.hypot() * 0.8, &m.iter().map(|r| r.inflate(-0.5, -0.5)).collect::<Vec<_>>()))
            && !rep.pictures.contains(&p)
        {
            return Err(format!("Text on page {} could not be removed, so nothing was changed.", p + 1));
        }
        let text = plain(&engine::text_of(page).iter().map(|c| c.s.as_str()).collect::<String>());
        if words.iter().any(|w| text.contains(w)) {
            rep.again.push(p);
        }
    }
    Ok((Arc::try_unwrap(out).unwrap_or_else(|a| a.to_vec()), rep))
}

fn plain(s: &str) -> String {
    s.chars().filter(|c| !c.is_whitespace()).flat_map(char::to_lowercase).collect()
}

/// The removed text, line by line, for finding other copies.
fn phrases(s: &Sheet, gone: &HashSet<usize>) -> Vec<String> {
    let mut out = vec![String::new()];
    let mut last: Option<usize> = None;
    for i in 0..s.glyphs.len() {
        if !gone.contains(&i) {
            continue;
        }
        if last.is_none_or(|l| s.glyphs[l].s != " " && s.glyphs[i].s != " " && s.follows(l, i).is_none() || i > l + 1) {
            out.push(String::new());
        }
        *out.last_mut().unwrap() += &s.glyphs[i].s;
        last = Some(i);
    }
    let mut v: Vec<String> = out.iter().map(|s| plain(s)).filter(|s| s.chars().count() >= 4).collect();
    v.sort();
    v.dedup();
    v
}

/// One command with its values.
struct Cmd {
    op: Vec<u8>,
    range: Range<usize>,
    nums: Vec<f64>,
    name: Option<Vec<u8>>,
    text: bool,
}

fn commands(b: &[u8]) -> Vec<Cmd> {
    let mut w = Words { b, at: 0 };
    let mut out = vec![];
    let (mut nums, mut name, mut text, mut start) = (vec![], None, false, None);
    while let Some((t, r)) = w.next() {
        start.get_or_insert(r.start);
        match t {
            Tok::Num(n) => nums.push(n),
            Tok::Name(n) => name = Some(n),
            Tok::Text(t) => text |= !t.is_empty(),
            Tok::Op(o) if matches!(&o[..], b"true" | b"false" | b"null") => {}
            Tok::Op(op) => {
                if op == b"BI" {
                    w.skip_picture();
                }
                out.push(Cmd { op, range: start.take().unwrap()..w.at, nums: std::mem::take(&mut nums), name: name.take(), text });
                text = false;
            }
            _ => {}
        }
    }
    out
}

fn matrix(v: &[f64]) -> Option<Affine> {
    let v: [f64; 6] = v.get(..6)?.try_into().ok()?;
    Some(Affine::new(v))
}

fn write(b: &[u8], mut fixes: Vec<Fix>) -> Vec<u8> {
    fixes.sort_by_key(|f| std::cmp::Reverse(f.0.start));
    let mut b = b.to_vec();
    for (r, s) in fixes {
        b.splice(r, format!(" {s} ").bytes());
    }
    b
}

struct Cleaner<'a> {
    d: &'a mut Document,
    s: &'a Sheet,
    marks: &'a [Rect],
    fixes: Vec<Vec<Fix>>,
    /// New pictures for each part: name and object.
    new: Vec<Vec<(String, ObjectId)>>,
    old: &'a mut HashSet<ObjectId>,
}

/// One piece of an outline.
struct Piece {
    range: Range<usize>,
    pts: Vec<Point>,
    curved: bool,
}

impl Cleaner<'_> {
    fn part(&mut self, me: usize, mut tf: Affine) -> Res<()> {
        let s = self.s;
        let part = &s.parts[me];
        let hard = |k: &[u8], f: fn(&Dictionary) -> bool| {
            sub(self.d, &part.res, k).iter().any(|(_, v)| match direct(self.d, v) {
                Object::Dictionary(x) => f(x),
                Object::Stream(x) => f(&x.dict),
                _ => false,
            })
        };
        if hard(b"Pattern", |x| x.get(b"PatternType").and_then(|n| n.as_i64()).ok() == Some(1)) {
            return Err("it uses drawn patterns".into());
        }
        if hard(b"ExtGState", |x| x.get(b"SMask").is_ok_and(|m| !matches!(m, Object::Name(_)))) {
            return Err("it uses soft masks".into());
        }
        let images = sub(self.d, &part.res, b"XObject");
        let mut saved = vec![];
        let mut path: Vec<Piece> = vec![];
        let mut clip = false;
        let mut start = Point::ZERO;
        for c in commands(&part.data) {
            let n = &c.nums;
            let r = c.range.clone();
            let to = |path: &mut Vec<Piece>, pts: &[usize]| {
                if path.is_empty() {
                    path.push(Piece { range: r.start..r.start, pts: vec![], curved: false });
                }
                let p = path.last_mut().unwrap();
                p.range.end = r.end;
                p.pts.extend(pts.iter().filter_map(|i| Some(tf * Point::new(*n.get(*i)?, *n.get(i + 1)?))));
                p.curved |= pts.len() > 1;
            };
            match &c.op[..] {
                b"q" => saved.push(tf),
                b"Q" => tf = saved.pop().unwrap_or(tf),
                b"cm" => tf *= matrix(n).ok_or("odd matrix")?,
                b"m" => {
                    path.push(Piece { range: r.clone(), pts: vec![], curved: false });
                    to(&mut path, &[0]);
                    start = path.last().unwrap().pts.first().copied().unwrap_or(start);
                }
                b"l" => to(&mut path, &[0]),
                b"c" => to(&mut path, &[0, 2, 4]),
                b"v" | b"y" => to(&mut path, &[0, 2]),
                b"h" => {
                    to(&mut path, &[]);
                    let p = path.last_mut().unwrap();
                    p.pts.push(start);
                }
                b"re" if n.len() >= 4 => {
                    let (x, y, w, h) = (n[0], n[1], n[2], n[3]);
                    let pts = [(x, y), (x + w, y), (x + w, y + h), (x, y + h), (x, y)].map(|p| tf * Point::from(p));
                    path.push(Piece { range: r, pts: pts.to_vec(), curved: false });
                }
                b"W" | b"W*" => clip = true,
                b"n" | b"S" | b"s" | b"f" | b"F" | b"f*" | b"B" | b"B*" | b"b" | b"b*" => {
                    self.outline(me, std::mem::take(&mut path), clip, c.op == b"n", r)?;
                    clip = false;
                }
                b"BI" => {
                    let b = tf.transform_rect_bbox(Rect::new(0.0, 0.0, 1.0, 1.0));
                    if self.marks.iter().any(|m| holds(*m, b)) {
                        self.fixes[me].push((r, String::new()));
                    } else if self.marks.iter().any(|m| meets(*m, b)) {
                        return Err("a picture is stored among the commands".into());
                    }
                }
                // These carry a plain copy of the text for screen readers.
                b"BDC" | b"DP" => {
                    let raw = &part.data[r.clone()];
                    let has = |w: &[u8]| raw.windows(w.len()).any(|x| x == w);
                    if has(b"/ActualText") || has(b"/Alt") || has(b"/E") {
                        self.fixes[me].push((r, if c.op == b"DP" { String::new() } else { "/Span BMC".into() }));
                    }
                }
                b"Do" => {
                    if let Some((_, kid)) = part.kids.iter().find(|k| r.start <= k.0.start && k.0.end <= r.end) {
                        let form = s.parts[*kid].form.and_then(|f| self.d.get_object(f).ok()).and_then(|o| o.as_stream().ok());
                        let m: Vec<f64> = form.and_then(|f| get(self.d, &f.dict, b"Matrix")).and_then(|m| m.as_array().ok()).into_iter().flatten().filter_map(|o| num(direct(self.d, o))).collect();
                        self.part(*kid, tf * matrix(&m).unwrap_or(Affine::IDENTITY))?;
                        continue;
                    }
                    let Some(id) = c.name.as_ref().and_then(|n| images.get(n).ok()?.as_reference().ok()) else { continue };
                    // A group of drawings that could not be opened may hold anything, so it is not passed by.
                    let form = self.d.get_object(id).ok().and_then(|o| o.as_stream().ok()).is_some_and(|s| s.dict.get(b"Subtype").and_then(Object::as_name).is_ok_and(|n| n == b"Form"));
                    if form {
                        return Err("A part of the page could not be read.".into());
                    }
                    let b = tf.transform_rect_bbox(Rect::new(0.0, 0.0, 1.0, 1.0));
                    if self.marks.iter().any(|m| holds(*m, b)) {
                        self.fixes[me].push((r, String::new()));
                        self.old.insert(id);
                    } else if self.marks.iter().any(|m| meets(*m, b)) {
                        let new = blacken(self.d, id, tf, self.marks)?;
                        self.old.insert(id);
                        let name = format!("FolioR{}", new.0);
                        self.fixes[me].push((r, format!("/{name} Do")));
                        self.new[me].push((name, new));
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn outline(&mut self, me: usize, path: Vec<Piece>, clip: bool, unseen: bool, end: Range<usize>) -> Res<()> {
        let mut drop = vec![];
        for p in &path {
            let Some(first) = p.pts.first() else { continue };
            let b = p.pts.iter().fold(Rect::from_points(*first, *first), |b, q| b.union_pt(*q));
            let level = p.pts.windows(2).all(|w| (w[0].x - w[1].x).abs() < 0.01 || (w[0].y - w[1].y).abs() < 0.01);
            // Boxes and single lines that go on outside a mark tell nothing about what was under it.
            let simple = !p.curved && (p.pts.len() <= 2 || (p.pts.len() <= 6 && level));
            if !clip && self.marks.iter().any(|m| holds(*m, b)) {
                drop.push(p.range.clone());
            } else if !simple && !(unseen && !clip) && self.marks.iter().any(|m| p.pts.iter().any(|q| m.contains(*q))) {
                return Err("a drawing is partly under a mark".into());
            }
        }
        if drop.len() == path.len() && !path.is_empty() {
            self.fixes[me].push((path[0].range.start..end.end, String::new()));
        } else {
            self.fixes[me].extend(drop.into_iter().map(|r| (r, String::new())));
        }
        Ok(())
    }
}

/// Take the marked content out of the page commands.
fn clean(d: &mut Document, id: ObjectId, s: &Sheet, gone: &HashSet<usize>, tf: Affine, marks: &[Rect], old: &mut HashSet<ObjectId>) -> Res<()> {
    if s.shows.iter().any(|s| s.letters.is_empty() && s.items.iter().any(|i| matches!(i, Item::Text(t) if !t.is_empty()))) {
        return Err("it has hidden text".into());
    }
    if s.owner.iter().any(|o| o.is_none()) {
        return Err("some letters cannot be traced".into());
    }
    let n = s.parts.len();
    let mut c = Cleaner { d, s, marks, fixes: (0..n).map(|_| vec![]).collect(), new: (0..n).map(|_| vec![]).collect(), old };
    c.part(0, tf)?;
    let Cleaner { mut fixes, new, .. } = c;
    for x in s.shows.iter().filter(|x| x.letters.clone().any(|l| gone.contains(&l))) {
        fixes[x.stream].push((x.range.clone(), without(s, x, gone)));
    }
    let mut made: HashMap<usize, ObjectId> = HashMap::new();
    for i in (0..n).rev() {
        let part = &s.parts[i];
        let mut res = part.res.clone();
        let mut forms = sub(d, &res, b"XObject");
        for (name, id) in &new[i] {
            forms.set(name.as_str(), *id);
        }
        for (at, kid) in &part.kids {
            if let Some(id) = made.get(kid) {
                let name = format!("FolioX{}", id.0);
                fixes[i].push((at.clone(), format!("/{name}")));
                forms.set(name, *id);
            }
        }
        if fixes[i].is_empty() && i > 0 {
            continue;
        }
        let b = tidy(&write(&part.data, std::mem::take(&mut fixes[i])));
        // Names that are no longer drawn would keep the removed pictures in the file.
        let used: HashSet<Vec<u8>> = commands(&b).into_iter().filter(|c| c.op == b"Do").filter_map(|c| c.name).collect();
        let mut left = Dictionary::new();
        for (k, v) in forms.iter().filter(|f| used.contains(f.0)) {
            left.set(k.clone(), v.clone());
        }
        res.set("XObject", left);
        // Named notes on the text may repeat it.
        let mut props = sub(d, &res, b"Properties");
        for (_, v) in props.iter_mut() {
            if let Ok(x) = direct(d, v).as_dict() {
                if ["ActualText", "Alt", "E"].iter().any(|k| x.has(k.as_bytes())) {
                    let mut x = x.clone();
                    ["ActualText", "Alt", "E"].iter().for_each(|k| _ = x.remove(k.as_bytes()));
                    *v = x.into();
                }
            }
        }
        if !props.is_empty() {
            res.set("Properties", props);
        }
        if let Some(f) = part.form {
            old.insert(f);
            let mut dict = d.get_object(f).and_then(|o| o.as_stream()).map_err(e)?.dict.clone();
            for k in ["Filter", "DecodeParms", "Length", "PieceInfo", "Metadata", "LastModified", "Ref", "OPI"] {
                dict.remove(k.as_bytes());
            }
            dict.set("Resources", res);
            let mut st = Stream::new(dict, b);
            let _ = st.compress();
            made.insert(i, d.add_object(st));
        } else {
            let mut out = b"q\n".to_vec();
            out.extend(b);
            out.extend("\nQ".repeat(part.open + 1).bytes());
            let mut st = Stream::new(dictionary! {}, out);
            let _ = st.compress();
            let st = d.add_object(st);
            let p = d.get_dictionary_mut(id).map_err(e)?;
            p.set("Contents", st);
            p.set("Resources", res);
        }
    }
    Ok(())
}

/// Write a text command without some letters. The space left is one number: separate ones would tell the
/// width of each letter, and so the letters.
fn without(s: &Sheet, x: &Show, gone: &HashSet<usize>) -> String {
    let mut out = String::from("[");
    let (mut l, mut skip, mut gap) = (x.letters.start, false, 0.0);
    for i in &x.items {
        match i {
            Item::Gap(n) if !skip => gap += n,
            Item::Gap(_) => {}
            Item::Text(t) => {
                for b in t.chunks(x.bytes) {
                    skip = gone.contains(&l);
                    if skip {
                        let g = &s.glyphs[l];
                        let next = (l + 1 < x.letters.end || x.linked).then(|| s.glyphs.get(l + 1)).flatten();
                        let ahead = next.map_or(s.width(l), |n| (n.at - g.at).dot(g.along.normalize()));
                        gap -= ahead / s.em(l) * 1000.0;
                    } else {
                        if gap != 0.0 {
                            out += &format!("{gap:.3}");
                            gap = 0.0;
                        }
                        out += &format!("<{}>", b.iter().map(|b| format!("{b:02x}")).collect::<String>());
                    }
                    l += 1;
                }
            }
        }
    }
    if gap != 0.0 && x.linked {
        out += &format!("{gap:.3}");
    }
    format!("{}{out}] TJ", x.lead)
}

/// Join moves between which nothing is drawn any more: they would tell where each removed letter was.
fn tidy(b: &[u8]) -> Vec<u8> {
    let list = commands(b);
    let mut fixes: Vec<Fix> = vec![];
    let (mut tlm, mut lead, mut size) = (Affine::IDENTITY, 0.0, 1.0);
    let mut saved = vec![];
    // Moves and empty text commands since the last letter.
    let mut wait: Vec<Range<usize>> = vec![];
    let (mut empty, mut moved, mut led, mut gap) = (false, false, false, 0.0);
    for c in &list {
        let v = |i: usize| c.nums.get(i).copied().unwrap_or(0.0);
        let show = matches!(&c.op[..], b"Tj" | b"TJ" | b"'" | b"\"");
        if (show && c.text) || c.op == b"ET" {
            if empty {
                let mut s = String::new();
                if led {
                    s += &format!("{lead} TL ");
                }
                if c.op != b"ET" {
                    if moved {
                        let m = tlm.as_coeffs();
                        s += &format!("{:.5} {:.5} {:.5} {:.5} {:.3} {:.3} Tm ", m[0], m[1], m[2], m[3], m[4], m[5]);
                    }
                    if gap != 0.0 && size != 0.0 {
                        s += &format!("[{:.3}] TJ", gap / size);
                    }
                }
                fixes.extend(wait.drain(..).map(|r| (r, String::new())));
                fixes.push((c.range.start..c.range.start, s));
            }
            wait.clear();
            (empty, moved, led, gap) = (false, false, false, 0.0);
        }
        let mut step = |x: f64, y: f64| {
            tlm *= Affine::translate((x, y));
            (moved, gap) = (true, 0.0);
            wait.push(c.range.clone());
        };
        match &c.op[..] {
            b"q" => saved.push((lead, size)),
            b"Q" => (lead, size) = saved.pop().unwrap_or((lead, size)),
            b"BT" => tlm = Affine::IDENTITY,
            b"TL" => lead = v(0),
            b"Tf" => size = v(0),
            b"Td" => step(v(0), v(1)),
            b"TD" => {
                lead = -v(1);
                led = true;
                step(v(0), v(1));
            }
            b"T*" => step(0.0, -lead),
            b"Tm" => {
                step(0.0, 0.0);
                tlm = matrix(&c.nums).unwrap_or(tlm);
            }
            b"'" | b"\"" => tlm *= Affine::translate((0.0, -lead)),
            b"TJ" | b"Tj" if !c.text => {
                empty = true;
                gap += c.nums.iter().sum::<f64>() * size;
                wait.push(c.range.clone());
            }
            _ => {}
        }
    }
    let b = write(b, fixes);

    // Saved states in which nothing is drawn.
    let mut fixes: Vec<Fix> = vec![];
    let mut open: Vec<(usize, bool, i32)> = vec![];
    for c in commands(&b) {
        match &c.op[..] {
            b"q" => open.push((c.range.start, false, 0)),
            b"Q" => {
                if let Some((from, drawn, tags)) = open.pop() {
                    if !drawn && tags == 0 {
                        fixes.retain(|f| f.0.start < from);
                        fixes.push((from..c.range.end, String::new()));
                    } else if let Some(o) = open.last_mut() {
                        o.1 |= drawn || tags != 0;
                    }
                }
            }
            op => {
                if let Some(o) = open.last_mut() {
                    o.1 |= c.text || matches!(op, b"S" | b"s" | b"f" | b"F" | b"f*" | b"B" | b"B*" | b"b" | b"b*" | b"Do" | b"sh" | b"BI");
                    o.2 += matches!(op, b"BMC" | b"BDC") as i32 - (op == b"EMC") as i32;
                }
            }
        }
    }
    write(&b, fixes)
}

/// The pixels of a picture, without its transparency.
fn pixels(d: &Document, id: ObjectId) -> Res<(usize, usize, Vec<u8>)> {
    let s = d.get_object(id).and_then(|o| o.as_stream()).map_err(e)?;
    let side = |k: &[u8]| get(d, &s.dict, k).and_then(num).unwrap_or(0.0) as usize;
    let (w, h) = (side(b"Width"), side(b"Height"));
    if w == 0 || h == 0 || w > 16000 || h > 16000 || w * h > 80_000_000 {
        return Err("a picture is too large".into());
    }
    // Let the drawing engine decode it, on a page of the same size.
    let mut t = Document::with_version("1.7");
    t.max_id = d.max_id;
    let mut s = s.clone();
    for k in ["SMask", "Interpolate", "Alternates", "OC"] {
        s.dict.remove(k.as_bytes());
    }
    let mut todo: Vec<Object> = vec![s.dict.clone().into()];
    while let Some(o) = todo.pop() {
        match o {
            Object::Reference(r) if !t.objects.contains_key(&r) => {
                let o = d.get_object(r).map_err(e)?.clone();
                todo.push(o.clone());
                t.objects.insert(r, o);
            }
            Object::Array(a) => todo.extend(a),
            Object::Dictionary(x) => todo.extend(x.iter().map(|x| x.1.clone())),
            Object::Stream(x) => todo.extend(x.dict.iter().map(|x| x.1.clone())),
            _ => {}
        }
    }
    let img = t.add_object(s);
    let c = t.add_object(Stream::new(dictionary! {}, format!("{w} 0 0 {h} 0 0 cm /I Do").into_bytes()));
    let root = t.new_object_id();
    let page = t.add_object(dictionary! {
        "Type" => "Page", "Parent" => root, "Contents" => c, "MediaBox" => vec![0.into(), 0.into(), (w as i64).into(), (h as i64).into()],
        "Resources" => dictionary! { "XObject" => dictionary! { "I" => img } },
    });
    t.objects.insert(root, dictionary! { "Type" => "Pages", "Count" => 1, "Kids" => vec![page.into()] }.into());
    let cat = t.add_object(dictionary! { "Type" => "Catalog", "Pages" => root });
    t.trailer.set("Root", cat);
    let pdf = engine::open(&Arc::new(edit::save(&mut t)?))?;
    let (rw, rh, px) = engine::raster(&pdf.pages()[0], &hayro::RenderCache::new(), 1.0);
    if (rw, rh) != (w, h) {
        return Err("a picture could not be read".into());
    }
    Ok((w, h, px.chunks_exact(4).flat_map(|p| [p[0], p[1], p[2]]).collect()))
}

/// Store pixels as a picture, in the smallest form that suits them.
fn store(w: usize, h: usize, rgb: &[u8]) -> Stream {
    let gray = rgb.chunks_exact(3).all(|p| p[0].abs_diff(p[1]) < 3 && p[1].abs_diff(p[2]) < 3);
    let bits = gray && rgb.iter().all(|v| *v < 3 || *v > 252);
    let make = |space: &str, depth: i64, data: Vec<u8>| {
        Stream::new(dictionary! { "Type" => "XObject", "Subtype" => "Image", "Width" => w as i64, "Height" => h as i64, "ColorSpace" => space, "BitsPerComponent" => depth }, data)
    };
    let one: Vec<u8> = if gray { rgb.iter().step_by(3).copied().collect() } else { rgb.to_vec() };
    if bits {
        let rows = one.chunks(w).flat_map(|r| r.chunks(8).map(|c| c.iter().enumerate().fold(0, |b, (i, v)| b | ((*v > 127) as u8) << (7 - i))));
        let mut s = make("DeviceGray", 1, rows.collect());
        let _ = s.compress();
        return s;
    }
    let (space, kind) = if gray { ("DeviceGray", image::ExtendedColorType::L8) } else { ("DeviceRGB", image::ExtendedColorType::Rgb8) };
    let mut jpg = vec![];
    let ok = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpg, 92).encode(&one, w as u32, h as u32, kind).is_ok();
    let mut s = make(space, 8, one);
    let _ = s.compress();
    if ok && jpg.len() * 2 < s.content.len() {
        s = make(space, 8, jpg);
        s.dict.set("Filter", "DCTDecode");
        s.allows_compression = false;
    }
    s
}

/// Copy a picture with the marked pixels replaced. `tf` puts the unit square on the page.
fn blacken(d: &mut Document, id: ObjectId, tf: Affine, marks: &[Rect]) -> Res<ObjectId> {
    let x = d.get_object(id).and_then(|o| o.as_stream()).map_err(e)?.dict.clone();
    if x.has(b"Mask") || matches!(get(d, &x, b"ImageMask"), Some(Object::Boolean(true))) {
        return Err("a picture has a mask".into());
    }
    if tf.determinant().abs() < 1e-9 {
        return Err("a picture has no size".into());
    }
    let back = tf.inverse();
    let paint = |w: usize, h: usize, px: &mut [u8], v: u8| {
        for m in marks {
            let r = back.transform_rect_bbox(*m);
            // One pixel more on each side, as edges are blended.
            let at = |v: f64, n: usize, up: f64| (v * n as f64 + up).clamp(0.0, n as f64) as usize;
            let (x0, x1) = (at(r.x0, w, -1.0), at(r.x1, w, 2.0));
            for y in at(1.0 - r.y1, h, -1.0)..at(1.0 - r.y0, h, 2.0) {
                if x0 < x1 {
                    px[(y * w + x0) * 3..(y * w + x1) * 3].fill(v);
                }
            }
        }
    };
    let (w, h, mut px) = pixels(d, id)?;
    paint(w, h, &mut px, 0);
    let mut s = store(w, h, &px);
    if let Some(m) = x.get(b"SMask").ok().and_then(|m| m.as_reference().ok()) {
        if d.get_object(m).and_then(|o| o.as_stream()).map_err(e)?.dict.has(b"Matte") {
            return Err("a picture has a mask".into());
        }
        // The see-through layer has the same outlines.
        let (w, h, mut px) = pixels(d, m)?;
        paint(w, h, &mut px, 255);
        let mask = store(w, h, &px);
        s.dict.set("SMask", d.add_object(mask));
    }
    Ok(d.add_object(s))
}

/// A page as it looks without its notes.
fn look(d: &Document, id: ObjectId, p: usize, scale: f32) -> Res<(usize, usize, Vec<u8>)> {
    let mut t = d.clone();
    t.get_dictionary_mut(id).map_err(e)?.remove(b"Annots");
    let pdf = engine::open(&Arc::new(edit::save(&mut t)?))?;
    let page = pdf.pages().get(p).ok_or("Page not found")?;
    Ok(engine::raster(page, &hayro::RenderCache::new(), scale))
}

/// The rest of the page must be as it was, and the marked letters must be gone.
fn check(before: &Document, after: &mut Document, id: ObjectId, p: usize, s: &Sheet, gone: &HashSet<usize>, marks: &[Rect]) -> Res<()> {
    let b = Arc::new(edit::save(after)?);
    let now = engine::open(&b)?.pages().get(p).map(engine::glyphs).ok_or("Page not found")?;
    let kept: Vec<_> = s.glyphs.iter().enumerate().filter(|(i, _)| !gone.contains(i)).map(|g| g.1).collect();
    if now.len() != kept.len() || kept.iter().zip(&now).any(|(a, b)| a.code != b.code || (a.at - b.at).hypot() > 0.5) {
        return Err("other text would move".into());
    }
    let (w, h, a) = look(before, id, p, 1.0)?;
    let (_, _, b) = look(after, id, p, 1.0)?;
    let mut bad = 0;
    for (i, (x, y)) in a.chunks_exact(4).zip(b.chunks_exact(4)).enumerate() {
        if (0..3).any(|c| x[c].abs_diff(y[c]) > 60) {
            let at = Point::new((i % w) as f64 + 0.5, (i / w) as f64 + 0.5);
            // A letter that was half under a mark is gone as a whole.
            bad += !marks.iter().any(|m| m.inflate(12.0, 12.0).contains(at)) as usize;
        }
    }
    if a.len() != b.len() || bad > w * h / 5000 { Err("the rest of the page would change".into()) } else { Ok(()) }
}

/// Pictures and forms a page draws.
fn drawn(s: &Sheet, d: &Document) -> Vec<ObjectId> {
    s.parts.iter().flat_map(|p| sub(d, &p.res, b"XObject").iter().filter_map(|x| x.1.as_reference().ok()).collect::<Vec<_>>()).collect()
}

/// Replace a page by a picture of it, with the text outside the marks still searchable.
#[allow(clippy::too_many_arguments)]
fn picture_page(d: &mut Document, id: ObjectId, p: usize, size: [f32; 2], tf: Affine, s: &Sheet, gone: &HashSet<usize>, marks: &[Rect]) -> Res<()> {
    let scale = (200.0f32 / 72.0).min(5000.0 / size[0].max(size[1]));
    let (w, h, px) = look(d, id, p, scale)?;
    let mut rgb: Vec<u8> = px.chunks_exact(4).flat_map(|p| [p[0], p[1], p[2]]).collect();
    for m in marks {
        let at = |v: f64, n: usize, up: f64| (v * scale as f64 + up).clamp(0.0, n as f64) as usize;
        let (x0, x1) = (at(m.x0, w, -1.0), at(m.x1, w, 2.0));
        for y in at(m.y0, h, -1.0)..at(m.y1, h, 2.0) {
            if x0 < x1 {
                rgb[(y * w + x0) * 3..(y * w + x1) * 3].fill(0);
            }
        }
    }
    let img = d.add_object(store(w, h, &rgb));
    let m = (tf.inverse() * Affine::new([size[0] as f64, 0.0, 0.0, -size[1] as f64, 0.0, size[1] as f64])).as_coeffs();
    let c = format!("q {} cm /P Do Q", m.map(|v| format!("{v:.4}")).join(" "));
    let c = d.add_object(Stream::new(dictionary! {}, c.into_bytes()));
    let page = d.get_dictionary_mut(id).map_err(e)?;
    page.set("Contents", c);
    page.set("Resources", dictionary! { "XObject" => dictionary! { "P" => img } });
    page.remove(b"Group");

    let mut words: Vec<crate::ocr::Word> = vec![];
    let mut last: Option<usize> = None;
    for (i, g) in s.glyphs.iter().enumerate() {
        if gone.contains(&i) || g.s.trim().is_empty() || g.along.hypot() == 0.0 || g.up.hypot() == 0.0 {
            last = None;
            continue;
        }
        let wide = s.width(i);
        let end = g.at + g.along.normalize() * wide;
        let to = [end.x as f32, end.y as f32];
        let near = last.and_then(|l| s.follows(l, i)).is_some_and(|gap| gap < 0.17 * g.up.hypot());
        match words.last_mut().filter(|_| near) {
            Some(w) => {
                w.s += &g.s;
                w.to = to;
            }
            None => words.push(crate::ocr::Word { s: g.s.clone(), from: [g.at.x as f32, g.at.y as f32], to, size: g.up.hypot() as f32 }),
        }
        last = Some(i);
    }
    edit::text_layer(d, p, tf, &words).map(|_| ())
}

/// Black boxes where content was removed.
fn boxes(d: &mut Document, id: ObjectId, tf: Affine, marks: &[Rect]) -> Res<()> {
    let back = tf.inverse();
    let mut c = String::from("\nq 0 g ");
    for m in marks {
        let r = back.transform_rect_bbox(*m);
        c += &format!("{:.2} {:.2} {:.2} {:.2} re f ", r.x0, r.y0, r.width(), r.height());
    }
    let s = d.add_object(Stream::new(dictionary! {}, (c + "Q").into_bytes()));
    let mut all: Vec<Object> = d.get_page_contents(id).into_iter().map(Object::from).collect();
    all.push(s.into());
    d.get_dictionary_mut(id).map_err(e)?.set("Contents", all);
    Ok(())
}

/// Remove notes, links and form fields that touch a mark.
fn notes(d: &mut Document, id: ObjectId, tf: Affine, marks: &[Rect]) -> Res<usize> {
    let Some(Object::Array(list)) = get(d, d.get_dictionary(id).map_err(e)?, b"Annots").cloned() else { return Ok(0) };
    let mut dead: HashSet<ObjectId> = HashSet::new();
    let mut left = vec![];
    let mut n = 0;
    for a in &list {
        let Ok(x) = direct(d, a).as_dict() else { continue };
        let v: Vec<f64> = get(d, x, b"Rect").and_then(|r| r.as_array().ok()).into_iter().flatten().filter_map(|o| num(direct(d, o))).collect();
        let hit = v.len() == 4 && {
            let r = tf.transform_rect_bbox(Rect::from_points((v[0], v[1]), (v[2], v[3])));
            marks.iter().any(|m| meets(*m, r))
        };
        if hit {
            n += 1;
            dead.extend(a.as_reference().ok());
            dead.extend(x.get(b"Popup").ok().and_then(|p| p.as_reference().ok()));
        } else {
            left.push(a.clone());
        }
    }
    if n == 0 {
        return Ok(0);
    }
    // Answers to a removed note go with it.
    left.retain(|a| {
        let to = |k: &[u8]| direct(d, a).as_dict().ok().and_then(|x| x.get(k).ok()?.as_reference().ok());
        !a.as_reference().is_ok_and(|r| dead.contains(&r)) && ![to(b"IRT"), to(b"Parent").filter(|_| direct(d, a).as_dict().is_ok_and(|x| !x.has(b"FT") && !x.has(b"T")))].iter().flatten().any(|r| dead.contains(r))
    });
    d.get_dictionary_mut(id).map_err(e)?.set("Annots", left);
    // A field without boxes goes too, as it holds the value.
    loop {
        let mut more = vec![];
        for (k, o) in d.objects.iter_mut() {
            let Ok(x) = o.as_dict_mut() else { continue };
            for key in [&b"Kids"[..], b"Fields", b"CO"] {
                if let Ok(Object::Array(v)) = x.get_mut(key) {
                    let was = v.len();
                    v.retain(|o| !o.as_reference().is_ok_and(|r| dead.contains(&r)));
                    if key == b"Kids" && v.is_empty() && was > 0 {
                        more.push(*k);
                    }
                }
            }
            if let Ok(Object::Dictionary(f)) = x.get_mut(b"AcroForm") {
                f.remove(b"XFA");
                for key in [&b"Fields"[..], b"CO"] {
                    if let Ok(Object::Array(v)) = f.get_mut(key) {
                        v.retain(|o| !o.as_reference().is_ok_and(|r| dead.contains(&r)));
                    }
                }
            }
            if x.has(b"Fields") {
                x.remove(b"XFA");
            }
        }
        for i in dead.drain() {
            d.objects.remove(&i);
        }
        if more.is_empty() {
            break;
        }
        dead.extend(more);
    }
    Ok(n)
}

/// Clear copies of the text that are kept away from the page.
fn other_copies(d: &mut Document, on: &HashSet<ObjectId>, words: &[String]) {
    let found = |o: &Object| {
        let t = plain(&lopdf::decode_text_string(o).unwrap_or_default());
        t.chars().count() >= 4 && words.iter().any(|w| t.contains(w.as_str()) || w.contains(&t))
    };
    // Titles may be kept in objects of their own.
    let titles: HashSet<ObjectId> = d.objects.iter().filter_map(|(k, o)| {
        let x = o.as_dict().ok()?;
        (x.has(b"Parent") && found(get(d, x, b"Title")?)).then_some(*k)
    }).collect();
    let info = d.trailer.get(b"Info").ok().and_then(|o| o.as_reference().ok());
    let facts: Vec<Vec<u8>> = info.and_then(|i| d.get_dictionary(i).ok()).into_iter().flatten().filter(|v| found(direct(d, v.1))).map(|v| v.0.clone()).collect();
    // A form may keep a second description of itself, with all the words on it.
    let form = d.catalog().ok().and_then(|c| c.get(b"AcroForm").ok().cloned());
    if let Some(Object::Reference(f)) = form
        && let Ok(f) = d.get_dictionary_mut(f)
    {
        f.remove(b"XFA");
    }
    if let Ok(c) = d.catalog_mut() {
        c.remove(b"Metadata");
        c.remove(b"PieceInfo");
        if let Ok(Object::Dictionary(f)) = c.get_mut(b"AcroForm") {
            f.remove(b"XFA");
        }
    }
    for (k, o) in d.objects.iter_mut() {
        let Ok(x) = o.as_dict_mut() else { continue };
        // Descriptions for screen readers.
        if x.has(b"S") && x.has(b"P") && x.get(b"Pg").ok().and_then(|p| p.as_reference().ok()).is_none_or(|p| on.contains(&p)) {
            for k in ["ActualText", "Alt", "E", "T"] {
                x.remove(k.as_bytes());
            }
        }
        if Some(*k) == info {
            facts.iter().for_each(|k| _ = x.remove(k));
        } else if titles.contains(k) {
            x.set("Title", Object::string_literal("Redacted"));
        }
    }
}

/// Pages often share one list of pictures. Take the old ones off the lists of pages that do not draw them.
fn unshare(d: &mut Document, old: &HashSet<ObjectId>) -> Res<()> {
    let ids = edit::pages(d);
    let mut nodes = HashSet::new();
    for id in ids {
        let mut up = d.get_dictionary(id).ok().and_then(|x| x.get(b"Parent").ok()?.as_reference().ok());
        while let Some(n) = up.filter(|n| nodes.insert(*n)) {
            up = d.get_dictionary(n).ok().and_then(|x| x.get(b"Parent").ok()?.as_reference().ok());
        }
        let Some(res) = edit::inherited(d, id, b"Resources") else { continue };
        let mut res = direct(d, &res).as_dict().cloned().unwrap_or_default();
        let mut forms = sub(d, &res, b"XObject");
        let listed: Vec<Vec<u8>> = forms.iter().filter(|f| f.1.as_reference().is_ok_and(|r| old.contains(&r))).map(|f| f.0.clone()).collect();
        if !listed.is_empty() {
            let mut data = vec![];
            for c in d.get_page_contents(id) {
                if let Ok(Object::Stream(s)) = d.get_object(c) {
                    data.extend(s.get_plain_content().map_err(e)?);
                    data.push(b'\n');
                }
            }
            // A group without a list of its own draws from the list of the page.
            for f in forms.iter().filter_map(|f| d.get_object(f.1.as_reference().ok()?).ok()?.as_stream().ok()) {
                if !f.dict.has(b"Resources") && f.dict.get(b"Subtype").and_then(Object::as_name).is_ok_and(|n| n == b"Form") {
                    data.extend(f.get_plain_content().unwrap_or_default());
                    data.push(b'\n');
                }
            }
            let used: HashSet<Vec<u8>> = commands(&data).into_iter().filter(|c| c.op == b"Do").filter_map(|c| c.name).collect();
            listed.iter().filter(|n| !used.contains(*n)).for_each(|n| _ = forms.remove(n));
            res.set("XObject", forms);
        }
        d.get_dictionary_mut(id).map_err(e)?.set("Resources", res);
    }
    for n in nodes {
        if let Ok(x) = d.get_dictionary_mut(n) {
            x.remove(b"Resources");
        }
    }
    Ok(())
}
