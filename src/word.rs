//! PDF pages to Word: what is on a page, with pictures, drawings, and tables with or without lines.
use crate::convert::encode_jpeg;
use crate::engine::{self, Ch, Shape4, Told};
use crate::fonts::Widths;
use crate::layout::{Align, Around, Columns, Item, Para, Seg, arrange, flow, segs, size};
use crate::retype::Face;
use hayro::RenderCache;
use hayro::hayro_interpret::hayro_syntax::page::Page;
use image::{ImageFormat, RgbImage};
use std::collections::HashMap;
use std::io::Cursor;

pub type Box4 = [f32; 4];

pub struct Picture {
    pub r: Box4,
    pub ext: &'static str,
    pub data: Vec<u8>,
}

pub struct Cell {
    /// Row, column, and how many of each it covers.
    pub at: [usize; 4],
    pub r: Box4,
    pub blocks: Vec<Block>,
    pub fill: Option<[u8; 3]>,
}

pub struct Table {
    pub r: Box4,
    pub columns: Vec<f32>,
    pub rows: Vec<f32>,
    /// The color of the lines around the cells, if the page draws any.
    pub lines: Option<[u8; 3]>,
    pub cells: Vec<Cell>,
}

pub enum Block {
    Text(Para),
    Picture(Picture),
    Table(Table),
    Columns(Columns),
    Rule(Box4, [u8; 3]),
}

impl Block {
    pub fn area(&self) -> Box4 {
        match self {
            Block::Text(p) => p.r,
            Block::Picture(p) => p.r,
            Block::Table(t) => t.r,
            Block::Columns(c) => c.r,
            Block::Rule(r, _) => *r,
        }
    }
}

/// How a piece of text looks in Word.
#[derive(Clone, Debug, PartialEq)]
pub struct Style {
    pub face: Option<usize>,
    /// The type size in half points.
    pub half: u32,
    pub color: [u8; 3],
    pub bold: bool,
    pub italic: bool,
    pub under: bool,
    pub strike: bool,
    /// Raised (1) or lowered (-1).
    pub raise: i8,
    pub link: Option<usize>,
}

/// What all pages of a document share.
#[derive(Default)]
pub struct Book {
    pub faces: Vec<Face>,
    pub styles: Vec<Style>,
    pub links: Vec<String>,
    pub widths: HashMap<Option<usize>, Widths>,
}

impl Book {
    pub fn style(&mut self, s: Style) -> usize {
        self.styles.iter().position(|o| *o == s).unwrap_or_else(|| {
            self.styles.push(s);
            self.styles.len() - 1
        })
    }
}

/// A page before its text is put in order.
pub struct Raw {
    pub size: [f32; 2],
    pub segs: Vec<Seg>,
    pub tables: Vec<Table>,
    pub pictures: Vec<Picture>,
    /// Pictures with a fixed place, and whether they are behind the text.
    pub floats: Vec<(Picture, bool)>,
    pub rules: Vec<(Box4, [u8; 3])>,
    pub around: Around,
    /// The page is one big picture without text, as in a scan before OCR.
    pub scan: bool,
}

impl Raw {
    pub fn empty(&self) -> bool {
        self.segs.is_empty() && self.tables.is_empty() && self.pictures.is_empty() && self.floats.is_empty()
    }
}

pub fn mid(r: &Box4) -> [f32; 2] {
    [(r[0] + r[2]) / 2.0, (r[1] + r[3]) / 2.0]
}

pub fn inside(p: [f32; 2], r: &Box4) -> bool {
    p[0] >= r[0] && p[0] < r[2] && p[1] >= r[1] && p[1] < r[3]
}

fn touch(a: &Box4, b: &Box4, gap: f32) -> bool {
    a[0] <= b[2] + gap && b[0] <= a[2] + gap && a[1] <= b[3] + gap && b[1] <= a[3] + gap
}

pub fn join(a: &Box4, b: &Box4) -> Box4 {
    [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])]
}

fn light(c: [u8; 3]) -> bool {
    c[0] as u32 * 3 + c[1] as u32 * 6 + c[2] as u32 > 2100
}

/// Turn a place back by quarter turns, so that sideways text stands upright.
fn turned(r: Box4, turn: u8, [w, h]: [f32; 2]) -> Box4 {
    match turn {
        1 => [r[1], w - r[2], r[3], w - r[0]],
        2 => [w - r[2], h - r[3], w - r[0], h - r[1]],
        3 => [h - r[3], r[0], h - r[1], r[2]],
        _ => r,
    }
}

/// Read one page. `links` are the areas that open an address.
pub fn read<'a>(p: &'a Page<'a>, cache: &RenderCache<'a>, told: &Told, links: &[(Box4, String)], book: &mut Book) -> Raw {
    let (w, h) = p.render_dimensions();
    let mut found = engine::scan(p, told);
    // A word printed across the page, such as DRAFT, is no part of the text. A page that is all askew is.
    let askew: Vec<bool> = found.text.iter().map(|c| found.looks[c.look].askew && c.s != "\n").collect();
    let letters = found.text.iter().filter(|c| !c.s.trim().is_empty()).count();
    let across = found.text.iter().zip(&askew).filter(|(c, a)| **a && !c.s.trim().is_empty()).count();
    if across > 0 && across * 2 < letters {
        let mut keep = askew.iter().map(|a| !a);
        found.text.retain(|_| keep.next().unwrap());
    }
    for c in found.text.iter_mut().filter(|c| c.s != "\n") {
        // A tab or another unseen sign inside a line is a space, and the sign that stands for the page number is taken.
        if c.s.chars().any(|x| x.is_control() || x == crate::layout::PAGE) {
            c.s = c.s.chars().map(|x| if x.is_control() { ' ' } else if x == crate::layout::PAGE { '□' } else { x }).collect();
        }
    }
    let count = |turn: u8| found.text.iter().filter(|c| !c.s.trim().is_empty() && found.looks[c.look].turn == turn).count();
    let turn = (0..4).rev().max_by_key(|t| count(*t)).unwrap_or(0);
    let whole = [w, h];
    let page = if turn % 2 == 1 { [h, w] } else { whole };
    if turn > 0 {
        found.text.iter_mut().for_each(|c| c.r = turned(c.r, turn, whole));
        found.shapes.iter_mut().for_each(|s| s.r = turned(s.r, turn, whole));
        found.rules.iter_mut().chain(&mut found.pictures).for_each(|r| *r = turned(*r, turn, whole));
    }
    let [w, h] = page;
    // Some programs draw lines as thin pictures.
    let thin = |r: &Box4| r[3] - r[1] < 3.0 && r[2] - r[0] > 10.0;
    found.rules.extend(found.pictures.iter().filter(|r| thin(r)));
    found.inks.resize(found.rules.len(), [0; 3]);
    // What lies beyond the edges of the page is not seen.
    let seen = |c: &Ch| c.s == "\n" || inside(mid(&c.r), &[0.0, 0.0, w, h]);
    found.text.retain(seen);
    let has_text = found.text.iter().filter(|c| !c.s.trim().is_empty()).count() > 15;
    let covers = |r: &Box4| (r[2] - r[0]) * (r[3] - r[1]) > w * h * 0.7;
    // Behind text, a page-sized picture is a scan or a background.
    let mut areas = found.pictures;
    let scan = !has_text && areas.iter().any(covers);
    if has_text {
        areas.retain(|r| !covers(r));
    }
    let grids = tables(&found.text, &found.rules, &found.shapes);
    let labels = runs(&found.text);
    let drawn = drawings(&found.shapes, &labels, &grids, [w, h]);
    areas.extend(&drawn);
    let mut areas = merge(areas);
    areas.retain(|r| r[2] - r[0] >= 8.0 && r[3] - r[1] >= 8.0 && !(has_text && covers(r) && !drawn.iter().any(|d| touch(d, r, 0.0))));
    // Text in another direction than the rest stays as it looks.
    let other = |l: &&Run| found.looks[found.text[l.from].look].turn != turn && l.n > 1;
    let aside: Vec<Box4> = labels.iter().filter(other).map(|l| l.r).filter(|r| !areas.iter().any(|a| holds(a, r))).collect();
    let near = areas.len();
    areas.extend(&aside);
    let pictures = if areas.is_empty() { vec![] } else { cut(p, cache, &areas, w.max(h), turn) };
    // Labels are part of the drawing now. Long texts stay in the document too.
    let mut hidden = vec![false; found.text.len()];
    for (k, p) in &pictures {
        // A few words on a photo are in its picture already, and must not be there twice.
        let most = if *k >= near || drawn.iter().any(|d| touch(d, &p.r, 0.0)) { 600 } else { 150 };
        {
            let within: Vec<&Run> = labels.iter().filter(|l| holds(&p.r, &l.r)).collect();
            if within.iter().map(|l| l.n).sum::<usize>() <= most {
                within.iter().for_each(|l| hidden[l.from..l.to].fill(true));
            }
        }
    }

    let filled = |s: &&Shape4| s.filled && s.solid && s.boxy && s.r[2] - s.r[0] > 10.0 && s.r[3] - s.r[1] > 6.0 && !(covers(&s.r) && light(s.color));
    let mut fills: Vec<(Box4, [u8; 3])> = found.shapes.iter().filter(filled).map(|s| (s.r, s.color)).collect();
    fills.retain(|f| !pictures.iter().any(|(_, p)| holds(&p.r, &f.0)));
    let dot = |s: &Shape4| {
        let (w, h) = (s.r[2] - s.r[0], s.r[3] - s.r[1]);
        (w > 1.2 && w < 9.0 && (w - h).abs() < 1.0).then(|| (s.r, if s.boxy { '▪' } else if s.filled { '•' } else { '◦' }))
    };
    let dots = found.shapes.iter().filter_map(dot).collect();

    // Lines under or through letters, other lines across the page, and links.
    let mut under = vec![0u8; found.text.len()];
    let mut rules: Vec<(Box4, [u8; 3])> = vec![];
    let few = if found.rules.len() > 6000 { 0 } else { usize::MAX };
    for (r, ink) in found.rules.iter().zip(&found.inks).take(few) {
        // The sides of a box are no lines of their own.
        let side = |s: &Shape4| s.boxy && s.r[3] - s.r[1] > 6.0 && (s.r[0] - r[0]).abs() < 1.0 && (s.r[2] - r[2]).abs() < 1.0 && ((s.r[1] - r[1]).abs() < 1.0 || (s.r[3] - r[3]).abs() < 1.0);
        if r[2] - r[0] < 4.0 || r[3] - r[1] > 3.0 || found.shapes.iter().any(side) || grids.iter().any(|g| inside(mid(r), &grown(&g.all(), 2.0))) || pictures.iter().any(|(_, p)| holds(&p.r, r)) {
            continue;
        }
        let mut on: Vec<(usize, u8)> = vec![];
        let mut reach = [f32::MAX, f32::MIN];
        for (i, c) in found.text.iter().enumerate().filter(|(i, c)| !hidden[*i] && c.s != "\n") {
            let m = mid(&c.r)[0];
            let size = (c.r[3] - c.r[1]) / 1.02;
            let down = (mid(r)[1] - (c.r[3] - size * 0.22)) / size;
            let kind = if (-0.03..0.36).contains(&down) { 1 } else if (-0.42..-0.16).contains(&down) { 2 } else { continue };
            if m > r[0] - 0.5 && m < r[2] + 0.5 {
                on.push((i, kind));
                reach = [reach[0].min(c.r[0]), reach[1].max(c.r[2])];
            }
        }
        if on.iter().any(|(i, _)| !found.text[*i].s.trim().is_empty()) && reach[0] - r[0] < 9.0 && r[2] - reach[1] < 9.0 {
            on.iter().for_each(|(i, k)| under[*i] |= k);
        } else if !rules.iter().any(|(o, _)| (mid(o)[1] - mid(r)[1]).abs() < 1.6 && o[0] < r[2] && r[0] < o[2]) {
            rules.push((*r, *ink));
        }
    }
    // Long lines are often drawn in pieces.
    rules.sort_by(|a, b| a.0[0].total_cmp(&b.0[0]));
    let mut whole_rules: Vec<(Box4, [u8; 3])> = vec![];
    for (r, c) in rules {
        match whole_rules.iter_mut().find(|o| (mid(&o.0)[1] - mid(&r)[1]).abs() < 1.0 && r[0] - o.0[2] < 3.0) {
            Some(o) => o.0 = join(&o.0, &r),
            None => whole_rules.push((r, c)),
        }
    }
    let mut rules = whole_rules;
    rules.retain(|(r, _)| r[2] - r[0] > 24.0);
    let links: Vec<(Box4, usize)> = links
        .iter()
        .map(|(r, u)| {
            let n = book.links.iter().position(|l| l == u).unwrap_or_else(|| {
                book.links.push(u.clone());
                book.links.len() - 1
            });
            (turned(*r, turn, whole), n)
        })
        .collect();
    for (i, c) in found.text.iter_mut().enumerate() {
        let l = &found.looks[c.look];
        let m = mid(&c.r);
        // White letters need the dark box or picture behind them.
        let seen = !light(l.color) || fills.iter().any(|f| inside(m, &f.0) && !light(f.1)) || pictures.iter().any(|(_, p)| inside(m, &p.r));
        let face = l.face.map(|f| &book.faces[f]);
        let s = Style {
            face: l.face,
            half: (l.size * 2.0).round().clamp(2.0, 3000.0) as u32,
            color: if seen { l.color } else { [0; 3] },
            bold: l.heavy || face.is_some_and(|f| f.bold),
            italic: l.slant || face.is_some_and(|f| f.italic),
            under: under[i] & 1 > 0,
            strike: under[i] & 2 > 0,
            raise: 0,
            link: links.iter().find(|k| inside(m, &k.0)).map(|k| k.1),
        };
        if let Some(x) = c.s.chars().next().filter(|x| !x.is_whitespace() && !hidden[i]) {
            let e = book.widths.entry(l.face).or_default().entry(x).or_default();
            *e = (e.0 + ((c.r[2] - c.r[0]) / l.size) as f64, e.1 + 1);
        }
        c.look = book.style(s);
    }

    let around = Around { fills, dots };
    let text = pick(&found.text, |i| !hidden[i]);
    let more = aligned(&text, &grids);
    let colors = |g: &Grid| g.lines.then(|| found.rules.iter().zip(&found.inks).find(|(r, _)| inside(mid(r), &grown(&g.all(), 2.0))).map_or([0; 3], |x| *x.1));
    let grids: Vec<(Grid, Option<[u8; 3]>)> = grids.into_iter().chain(more).map(|g| { let c = colors(&g); (g, c) }).collect();
    let (mut inline, mut floats) = (vec![], vec![]);
    for (k, p) in pictures {
        let behind = text.iter().any(|c| !c.s.trim().is_empty() && inside(mid(&c.r), &p.r)) && !grids.iter().any(|g| holds(&g.0.all(), &p.r));
        if behind || k >= near { floats.push((p, behind)) } else { inline.push(p) }
    }
    let (tables, text) = fill(text, &mut inline, grids, &around, book);
    Raw { size: page, segs: segs(&text, book), tables, pictures: inline, floats, rules, around, scan }
}

fn grown(r: &Box4, by: f32) -> Box4 {
    [r[0] - by, r[1] - by, r[2] + by, r[3] + by]
}

/// Everything on a page in reading order. `area` is the left and right side of the text.
pub fn blocks(raw: &mut Raw, area: [f32; 2], book: &mut Book) -> Vec<Block> {
    let mut items: Vec<Item> = std::mem::take(&mut raw.segs).into_iter().map(Item::Seg).collect();
    items.extend(std::mem::take(&mut raw.pictures).into_iter().map(Item::Picture));
    items.extend(std::mem::take(&mut raw.tables).into_iter().map(Item::Table));
    items.extend(std::mem::take(&mut raw.rules).into_iter().map(|(r, c)| Item::Rule(r, c)));
    arrange(items, area, &raw.around, book, 0)
}

/// Tables without lines among these pieces of text, and the text outside of them.
pub fn aligned_tables(mut v: Vec<Seg>, around: &Around, book: &mut Book) -> (Vec<Table>, Vec<Seg>) {
    v.sort_by_key(|s| s.order);
    let mut text: Vec<Ch> = vec![];
    for s in &v {
        if let Some(l) = text.last().cloned() {
            text.push(Ch { s: "\n".into(), ..l });
        }
        text.extend(s.text.iter().cloned());
    }
    let grids = aligned(&text, &[]);
    if grids.is_empty() {
        return (vec![], v);
    }
    let (tables, text) = fill(text, &mut vec![], grids.into_iter().map(|g| (g, None)).collect(), around, book);
    (tables, segs(&text, book))
}

/// `a` holds all of `b`, give or take a point.
fn holds(a: &Box4, b: &Box4) -> bool {
    a[0] <= b[0] + 1.0 && a[1] <= b[1] + 1.0 && a[2] >= b[2] - 1.0 && a[3] >= b[3] - 1.0
}

/// A piece of text without wide gaps, such as one label.
struct Run {
    from: usize,
    to: usize,
    r: Box4,
    /// Characters, without spaces.
    n: usize,
    caption: bool,
}

fn runs(t: &[Ch]) -> Vec<Run> {
    let mut out: Vec<Run> = vec![];
    let mut last: Option<usize> = None;
    for (i, c) in t.iter().enumerate() {
        if c.s == "\n" {
            last = None;
        }
        if c.s.trim().is_empty() {
            continue;
        }
        let size = (c.r[2] - c.r[0]).max(c.r[3] - c.r[1]);
        match (last.filter(|l| touch(&t[*l].r, &c.r, size)), out.last_mut()) {
            (Some(_), Some(o)) => (o.to, o.r, o.n) = (i + 1, join(&o.r, &c.r), o.n + 1),
            _ => out.push(Run { from: i, to: i + 1, r: c.r, n: 1, caption: false }),
        }
        last = Some(i);
    }
    for o in &mut out {
        let s: String = t[o.from..o.to].iter().map(|c| c.s.as_str()).collect();
        o.caption = ["Fig", "Table", "Chart", "Abb"].iter().any(|w| s.starts_with(w)) && s.contains(|c: char| c.is_ascii_digit());
    }
    out
}

/// Find charts and drawings among the shapes, and include their labels.
fn drawings(shapes: &[Shape4], text: &[Run], grids: &[Grid], [w, h]: [f32; 2]) -> Vec<Box4> {
    struct Group {
        r: Box4,
        bends: usize,
        bars: usize,
        framed: usize,
        flat: [usize; 2],
    }
    impl Group {
        fn add(self, o: Group) -> Group {
            Group {
                r: join(&self.r, &o.r),
                bends: self.bends + o.bends,
                bars: self.bars + o.bars,
                framed: self.framed + o.framed,
                flat: [self.flat[0] + o.flat[0], self.flat[1] + o.flat[1]],
            }
        }
    }
    let mut groups: Vec<Group> = vec![];
    for s in shapes {
        let r = s.r;
        let (sw, sh) = (r[2] - r[0], r[3] - r[1]);
        let plain = s.boxy || s.bends == 0;
        // Page borders and dividers would pull the whole page together.
        if s.bends == 0 && (sw * sh > w * h * 0.7 || (sw.min(sh) < 3.0 && (sw > w * 0.8 || sh > h * 0.8))) {
            continue;
        }
        if grids.iter().any(|g| inside(mid(&r), &g.all())) {
            continue;
        }
        let words: usize = if plain && sw > 8.0 && sh > 5.0 { text.iter().filter(|t| inside(mid(&t.r), &r)).map(|t| t.n).sum() } else { 0 };
        // A box around running text is only a box.
        if words > 200 {
            continue;
        }
        let mut g = Group { r, bends: 0, bars: 0, framed: 0, flat: [0, 0] };
        match (words > 0, s.bends) {
            (true, _) => g.framed = 1,
            (_, 0) if s.solid => g.bars = 1,
            (_, 0) if sw.min(sh) >= 3.0 => g.flat = [2, 2],
            (_, 0) => g.flat[(sh > sw) as usize] = 1,
            (_, n) => g.bends = n,
        }
        while let Some(i) = groups.iter().position(|o| touch(&o.r, &g.r, 6.0)) {
            g = g.add(groups.swap_remove(i));
        }
        groups.push(g);
        if groups.len() > 3000 {
            // A map or a technical drawing: all of it is one picture.
            return vec![shapes.iter().fold(shapes[0].r, |a, s| join(&a, &s.r))];
        }
    }
    // Drawings do not run across lines of ordinary text.
    let crosses = |r: &Box4| text.iter().any(|t| t.n > 40 && touch(&t.r, r, -1.0) && !holds(r, &t.r));
    let covers = |r: &Box4| text.iter().any(|t| t.n > 40 && touch(&t.r, r, -1.0));
    // Bars, dots and slices can stand further apart than lines.
    let ink = |g: &Group| g.framed == 0 && g.bars + g.bends > 0;
    // Bars on one baseline belong together even with wide gaps.
    let reach = |a: &Group, b: &Group| {
        let thin = |r: &Box4| (r[2] - r[0]).min(r[3] - r[1]);
        let level = a.bars > 0 && b.bars > 0 && ((a.r[3] - b.r[3]).abs() < 1.0 || (a.r[0] - b.r[0]).abs() < 1.0);
        if level { (thin(&a.r).min(thin(&b.r)) * 2.5).clamp(30.0, 80.0) } else { 30.0 }
    };
    let mut wide: Vec<Group> = vec![];
    for mut g in groups {
        while let Some(i) = wide.iter().position(|o| ink(o) && ink(&g) && touch(&o.r, &g.r, reach(o, &g)) && !covers(&join(&o.r, &g.r))) {
            g = g.add(wide.swap_remove(i));
        }
        wide.push(g);
    }
    // The short marks along an axis can stand a little apart from the bars.
    let small = |g: &Group| (g.r[2] - g.r[0]).max(g.r[3] - g.r[1]) < 10.0;
    let ticks: Vec<Box4> = wide.iter().filter(|g| g.flat != [0, 0] && small(g)).map(|g| g.r).collect();
    let mut out = vec![];
    for g in wide {
        let (gw, gh) = (g.r[2] - g.r[0], g.r[3] - g.r[1]);
        if gw.max(gh) < 30.0 || gw.min(gh) < 8.0 {
            continue;
        }
        let within: usize = text.iter().filter(|t| inside(mid(&t.r), &g.r)).map(|t| t.n).sum();
        let blank = within == 0 && g.flat[0] > 1 && g.flat[1] > 1;
        // Shaded rows of a table hold text. The bars of a chart mostly do not.
        let chart = g.bars >= 3 && g.bars > g.framed;
        // Lots of text means a page design, not a drawing.
        // One arrowhead has two slanted sides.
        if !(g.bends >= 2 || chart || blank) || within > 600 || crosses(&g.r) {
            continue;
        }
        let mut r = ticks.iter().filter(|t| touch(&g.r, t, 20.0)).fold(g.r, |a, t| join(&a, t));
        // Numbers along an axis first, then the title of the axis.
        for _ in 0..2 {
            let from = r;
            for t in text.iter().filter(|t| t.n <= 40 && !t.caption && touch(&from, &t.r, 12.0)) {
                let c = mid(&t.r);
                let beside = (c[0] > from[0] - 20.0 && c[0] < from[2] + 20.0) || (c[1] > from[1] && c[1] < from[3]);
                // The short last line of a paragraph belongs to that paragraph.
                let high = t.r[3] - t.r[1];
                let running = text.iter().any(|o| o.n > 40 && touch(&o.r, &t.r, high * 0.6));
                if beside && !running {
                    r = join(&r, &t.r);
                }
            }
        }
        out.push([(r[0] - 1.0).max(0.0), (r[1] - 1.0).max(0.0), (r[2] + 1.0).min(w), (r[3] + 1.0).min(h)]);
    }
    out
}

/// Many files store one picture as strips. Put touching pieces back together.
fn merge(mut v: Vec<Box4>) -> Vec<Box4> {
    let mut i = 0;
    while i < v.len() {
        match (i + 1..v.len()).find(|&j| touch(&v[i], &v[j], 0.7)) {
            Some(j) => {
                v[i] = join(&v[i], &v[j]);
                v.swap_remove(j);
                i = 0;
            }
            None => i += 1,
        }
    }
    v
}

/// Cut the pictures out of the drawn page, so masks, colors and rotation come out as seen.
/// Each comes with its place in `areas`.
fn cut<'a>(p: &'a Page<'a>, cache: &RenderCache<'a>, areas: &[Box4], longest: f32, turn: u8) -> Vec<(usize, Picture)> {
    let scale = (200.0f32 / 72.0).min(8000.0 / longest);
    let (w, h, px) = engine::raster(p, cache, scale);
    let (w, h, px) = match turn {
        0 => (w, h, px),
        t => {
            let Some(i) = image::RgbaImage::from_raw(w as u32, h as u32, px) else { return vec![] };
            let i = match t {
                1 => image::imageops::rotate270(&i),
                2 => image::imageops::rotate180(&i),
                _ => image::imageops::rotate90(&i),
            };
            (i.width() as usize, i.height() as usize, i.into_raw())
        }
    };
    let mut out = vec![];
    for (k, r) in areas.iter().enumerate() {
        let edge = |v: f32, max: usize| ((v * scale).round().max(0.0) as usize).min(max);
        let (x0, y0, x1, y1) = (edge(r[0], w), edge(r[1], h), edge(r[2], w), edge(r[3], h));
        if x1 <= x0 || y1 <= y0 {
            continue;
        }
        let rgb: Vec<u8> =
            (y0..y1).flat_map(|y| px[(y * w + x0) * 4..(y * w + x1) * 4].chunks_exact(4)).flat_map(|c| [c[0], c[1], c[2]]).collect();
        // A single flat color is decoration or an empty mask.
        if rgb.chunks_exact(3).all(|c| c == &rgb[..3]) {
            continue;
        }
        let Some(img) = RgbImage::from_raw((x1 - x0) as u32, (y1 - y0) as u32, rgb) else { continue };
        let mut png = vec![];
        let sharp = img.write_to(&mut Cursor::new(&mut png), ImageFormat::Png).is_ok();
        let (ext, data) = match encode_jpeg(&img) {
            Ok(j) if !sharp || j.len() * 3 < png.len() * 2 => ("jpeg", j),
            _ if sharp => ("png", png),
            _ => continue,
        };
        out.push((k, Picture { r: *r, ext, data }));
    }
    out
}

/// Take out the characters that `keep` accepts, with a break wherever others were skipped.
fn pick(t: &[Ch], keep: impl Fn(usize) -> bool) -> Vec<Ch> {
    let mut out: Vec<Ch> = vec![];
    let mut last = None;
    for (i, c) in t.iter().enumerate().filter(|(i, _)| keep(*i)) {
        if let (Some(l), Some(p)) = (last, out.last())
            && l + 1 != i
            && p.s != "\n"
        {
            let same = (mid(&p.r)[1] - mid(&c.r)[1]).abs() < (c.r[3] - c.r[1]) * 0.5;
            let (r, look) = (p.r, p.look);
            out.push(Ch { s: if same { " " } else { "\n" }.into(), r, look });
        }
        last = Some(i);
        out.push(c.clone());
    }
    out
}

/// Grids that hold text, and so are tables.
fn tables(text: &[Ch], rules: &[Box4], shapes: &[Shape4]) -> Vec<Grid> {
    let mut used = vec![false; text.len()];
    let mut out = grids(rules);
    out.retain(|g| {
        // A curve across the grid means a chart.
        let all = g.all();
        let curve = |s: &Shape4| s.bends > 0 && inside(mid(&s.r), &all) && s.r[2] - s.r[0] > (all[2] - all[0]) * 0.4;
        if shapes.iter().any(curve) {
            return false;
        }
        let mut filled = vec![false; g.cells.len()];
        let mut here = vec![];
        for (i, c) in text.iter().enumerate().filter(|(i, c)| !used[*i] && !c.s.trim().is_empty()) {
            if let Some(k) = g.cells.iter().position(|a| inside(mid(&c.r), &g.area(a))) {
                filled[k] = true;
                here.push(i);
            }
        }
        // Charts and drawings have grids too, but little text in them.
        let n = filled.iter().filter(|f| **f).count();
        let table = n >= 2 && n * 4 >= g.cells.len();
        if table {
            here.iter().for_each(|i| used[*i] = true);
        }
        table
    });
    out
}

/// Text on one height, from left to right, as positions in the list of runs.
struct Row {
    r: Box4,
    runs: Vec<usize>,
}

/// Find tables without lines: rows of short texts that leave the same strips of paper empty.
fn aligned(text: &[Ch], grids: &[Grid]) -> Vec<Grid> {
    let mut runs = runs(text);
    runs.retain(|r| !grids.iter().any(|g| inside(mid(&r.r), &g.all())));
    let mut order: Vec<usize> = (0..runs.len()).collect();
    order.sort_by(|a, b| mid(&runs[*a].r)[1].total_cmp(&mid(&runs[*b].r)[1]));
    let mut rows: Vec<Row> = vec![];
    for i in order {
        let r = runs[i].r;
        match rows.last_mut() {
            // Texts beside each other may stand a little higher or lower.
            Some(o) if {
                let beside = o.runs.iter().all(|k| runs[*k].r[2] < r[0] || runs[*k].r[0] > r[2]);
                mid(&r)[1] - mid(&runs[o.runs[0]].r)[1] < (r[3] - r[1]) * if beside { 0.55 } else { 0.3 }
            } =>
            {
                o.r = join(&o.r, &r);
                o.runs.push(i);
            }
            _ => rows.push(Row { r, runs: vec![i] }),
        }
    }
    for o in &mut rows {
        o.runs.sort_by(|a, b| runs[*a].r[0].total_cmp(&runs[*b].r[0]));
    }
    // Rows of dots belong to a table of contents, which is not a table.
    let leads = |r: &Row| r.runs.iter().any(|i| text[runs[*i].from..runs[*i].to].iter().rev().filter(|c| !c.s.trim().is_empty()).skip_while(|c| c.s != ".").take_while(|c| c.s == ".").count() >= 4);
    let mut out = vec![];
    let mut at = 0;
    while at < rows.len() {
        if leads(&rows[at]) {
            at += 1;
            continue;
        }
        let mut best: Option<(usize, usize, Grid)> = None;
        let mut end = at + 1;
        // Long tables only need to be looked at up to a page of rows.
        while rows[at].runs.len() > 1 && end < rows.len() && end - at < 200 {
            let (a, b) = (&rows[end - 1], &rows[end]);
            let high = (a.r[3] - a.r[1]).min(b.r[3] - b.r[1]);
            // A large gap or a line of running text ends the table.
            // The number of the page can stand right below a table.
            let number = |r: &Row| r.runs.len() == 1 && runs[r.runs[0]].n <= 4 && text[runs[r.runs[0]].from..runs[r.runs[0]].to].iter().all(|c| c.s.trim().chars().all(|c| c.is_ascii_digit()));
            if end + 1 == rows.len() && number(b) {
                break;
            }
            if b.r[1] - a.r[3] > high * 1.8 || (b.runs.len() == 1 && runs[b.runs[0]].n > 60) || leads(b) {
                break;
            }
            end += 1;
            if let Some((score, g)) = grid_of(text, &runs, &rows[at..end])
                && best.as_ref().is_none_or(|b| score >= b.0)
            {
                best = Some((score, end, g));
            }
        }
        match best {
            Some((_, end, g)) => {
                out.push(g);
                at = end;
            }
            None => at += 1,
        }
    }
    out
}

/// The table these rows form, if they do, and how good it is.
fn grid_of(text: &[Ch], runs: &[Run], rows: &[Row]) -> Option<(usize, Grid)> {
    let most = rows.iter().map(|r| r.runs.len()).max()?;
    let full = |r: &Row| r.runs.len() > 1 && r.runs.len() * 4 >= most * 3;
    if rows.iter().filter(|r| full(r)).count() < 3 {
        return None;
    }
    // The columns are what the full rows cover. Headings may span several.
    let mut parts: Vec<[f32; 2]> = rows.iter().filter(|r| full(r)).flat_map(|r| &r.runs).map(|i| [runs[*i].r[0], runs[*i].r[2]]).collect();
    parts.sort_by(|a, b| a[0].total_cmp(&b[0]));
    let mut cols: Vec<[f32; 2]> = vec![];
    for p in parts {
        match cols.last_mut() {
            Some(c) if p[0] < c[1] + 4.0 => c[1] = c[1].max(p[1]),
            _ => cols.push(p),
        }
    }
    let n = cols.len();
    if !(2..=63).contains(&n) {
        return None;
    }
    let span = |r: &Box4| {
        let hit = |c: &[f32; 2]| r[0] < c[1] && r[2] > c[0];
        let a = cols.iter().position(hit).unwrap_or_else(|| cols.iter().rposition(|c| c[0] <= r[0]).unwrap_or(0));
        (a, cols.iter().rposition(hit).unwrap_or(a).max(a))
    };
    // Single lines may only be the rest of a cell or a heading inside the table.
    let last = rows.last()?;
    let first_word = |i: usize| text[runs[i].from..runs[i].to].iter().find(|c| !c.s.trim().is_empty()).and_then(|c| c.s.chars().next());
    if last.runs.len() == 1 && span(&runs[last.runs[0]].r).0 == 0 {
        return None;
    }
    if rows.iter().any(|r| r.runs.len() == 1 && runs[r.runs[0]].n > 40 && { let (a, b) = span(&runs[r.runs[0]].r); b > a }) {
        return None;
    }

    // Articles in columns, and lists, look much like tables.
    let mut lengths = vec![vec![]; n];
    let (mut pairs, mut by_row) = (0, 0);
    for r in rows.iter().filter(|r| full(r)) {
        for i in &r.runs {
            lengths[span(&runs[*i].r).0].push(runs[*i].n);
        }
        for w in r.runs.windows(2) {
            pairs += 1;
            by_row += (w[1] == w[0] + 1) as usize;
        }
    }
    let typical: Vec<usize> = lengths
        .iter_mut()
        .map(|l| {
            l.sort_unstable();
            l.get(l.len() / 2).copied().unwrap_or(0)
        })
        .collect();
    let longer = |k: usize| typical.iter().filter(|t| **t >= k).count();
    if longer(25) > 1 || (longer(14) > 1 && by_row * 2 < pairs) {
        return None;
    }
    let marker = |r: &&Row| {
        let s: String = text[runs[r.runs[0]].from..runs[r.runs[0]].to].iter().map(|c| c.s.as_str()).collect();
        let s = s.trim();
        s.chars().count() <= 5 && (s.ends_with(['.', ')', ':']) || !s.contains(|c: char| c.is_alphanumeric()))
    };
    let wide_rows: Vec<&Row> = rows.iter().filter(|r| full(r)).collect();
    if n == 2 && wide_rows.iter().filter(|r| marker(r)).count() * 3 > wide_rows.len() * 2 {
        return None;
    }

    // Join the lines of a wrapped cell to the row they belong to.
    let step = |i: usize| mid(&rows[i].r)[1] - mid(&rows[i - 1].r)[1];
    let mut steps: Vec<f32> = (1..rows.len()).filter(|i| full(&rows[*i])).map(step).collect();
    steps.sort_by(f32::total_cmp);
    let usual = steps.get(steps.len() / 2).copied().unwrap_or(0.0);
    let mut lines: Vec<Vec<usize>> = vec![];
    for (i, r) in rows.iter().enumerate() {
        let partial = i > 0 && r.runs.len() < rows[i - 1].runs.len().max(2) && (r.runs.len() == 1 || span(&runs[r.runs[0]].r).0 > 0);
        let small = r.runs.iter().all(|k| first_word(*k).is_some_and(char::is_lowercase));
        // The second line of a cell may follow another wrapped line.
        let after = i > 0 && lines.last().is_some_and(|l| l.len() > 1) && r.runs.len() == 1 && step(i) < usual * 0.85;
        if (partial && (small || step(i) < usual * 0.85)) || after {
            lines.last_mut()?.push(i);
        } else {
            lines.push(vec![i]);
        }
    }
    if lines.len() < 3 {
        return None;
    }

    let boxes: Vec<Box4> = lines.iter().map(|l| l.iter().skip(1).fold(rows[l[0]].r, |a, i| join(&a, &rows[*i].r))).collect();
    let all = boxes.iter().skip(1).fold(boxes[0], |a, b| join(&a, b));
    let between = |v: Vec<f32>, a: f32, b: f32| [vec![a - 1.0], v, vec![b + 1.0]].concat();
    let ys = between(boxes.windows(2).map(|w| (w[0][3] + w[1][1]) / 2.0).collect(), all[1], all[3]);
    let xs = between(cols.windows(2).map(|w| (w[0][1] + w[1][0]) / 2.0).collect(), all[0], all[2]);
    let (mut cells, mut filled) = (vec![], 0);
    for (y, l) in lines.iter().enumerate() {
        // Which columns share a cell: those that one text runs across.
        let mut tied = vec![false; n];
        let mut used = vec![false; n];
        for i in l.iter().flat_map(|i| &rows[*i].runs) {
            let (a, b) = span(&runs[*i].r);
            tied[a + 1..=b].fill(true);
            used[a..=b].fill(true);
        }
        let mut x = 0;
        while x < n {
            let wide = 1 + (x + 1..n).take_while(|k| tied[*k]).count();
            filled += used[x..x + wide].contains(&true) as usize;
            cells.push([y, x, 1, wide]);
            x += wide;
        }
    }
    if filled * 2 < cells.len() {
        return None;
    }
    Some((rows.iter().filter(|r| r.runs.len() > 1).count() * (n - 1), Grid { lines: false, xs, ys, cells }))
}

/// Put text and pictures into the cells of tables. Returns the tables and the text outside of them.
fn fill(text: Vec<Ch>, pictures: &mut Vec<Picture>, grids: Vec<(Grid, Option<[u8; 3]>)>, around: &Around, book: &mut Book) -> (Vec<Table>, Vec<Ch>) {
    let mut used = vec![false; text.len()];
    let mut out = vec![];
    for (g, lines) in grids {
        let mut owner = vec![None; text.len()];
        for (i, c) in text.iter().enumerate().filter(|(i, _)| !used[*i]) {
            owner[i] = g.cells.iter().position(|a| inside(mid(&c.r), &g.area(a)));
        }
        let own: Vec<Vec<Seg>> = (0..g.cells.len()).map(|k| segs(&pick(&text, |i| owner[i] == Some(k)), book)).collect();
        // The same room is left on both sides of a cell.
        let pads = own.iter().zip(&g.cells).flat_map(|(v, at)| v.iter().map(|s| s.r[0] - g.area(at)[0]));
        let pad = pads.fold(8.0f32, f32::min).max(0.0);
        let mut cells = vec![];
        for (v, at) in own.into_iter().zip(&g.cells) {
            let r = g.area(at);
            let (inner, rest) = std::mem::take(pictures).into_iter().partition(|p: &Picture| inside(mid(&p.r), &r));
            *pictures = rest;
            // Without lines, all text in a cell is one entry.
            let area = [r[0] + pad, if g.lines { r[2] - pad } else { f32::MIN }];
            let items = v.into_iter().map(Item::Seg).chain(inner.into_iter().map(Item::Picture)).collect();
            let mut blocks = flow(items, area, &Around::default(), book, 0);
            for b in &mut blocks {
                if let Block::Text(p) = b {
                    p.right = p.right.max(r[2] - pad);
                }
            }
            let fits = |f: &&(Box4, [u8; 3])| inside(mid(&r), &f.0) && f.0[2].min(r[2]) - f.0[0].max(r[0]) > (r[2] - r[0]) * 0.6;
            let fill = around.fills.iter().filter(fits).min_by(|a, b| size(&a.0).total_cmp(&size(&b.0))).map(|f| f.1);
            cells.push(Cell { at: *at, r, blocks, fill });
        }
        line_up(&mut cells, g.xs.len() - 1);
        for (u, o) in used.iter_mut().zip(&owner) {
            *u |= o.is_some();
        }
        let steps = |v: &[f32]| v.windows(2).map(|w| w[1] - w[0]).collect();
        out.push(Table { r: g.all(), columns: steps(&g.xs), rows: steps(&g.ys), lines, cells });
    }
    (out, pick(&text, |i| !used[i]))
}

/// Find out how the short texts in each column of a table are aligned.
fn line_up(cells: &mut [Cell], columns: usize) {
    for x in 0..columns {
        let mut v: Vec<(&mut Para, Box4)> = vec![];
        for c in cells.iter_mut().filter(|c| c.at[1] == x && c.at[3] == 1) {
            let r = c.r;
            if let [Block::Text(p)] = &mut c.blocks[..]
                && p.lines == 1
                && p.bullet.is_none()
            {
                v.push((p, r));
            }
        }
        if v.len() < 2 {
            continue;
        }
        let place = |r: &Box4, k: usize| [r[0], r[2], mid(r)[0]][k];
        let kinds = [Align::Left, Align::Right, Align::Center];
        let mut best: Vec<(usize, usize, f32)> = (0..3)
            .map(|k| {
                let all: Vec<f32> = v.iter().map(|p| place(&p.0.r, k)).collect();
                let count = |a: f32| all.iter().filter(|b| (**b - a).abs() < 1.2).count();
                let at = all.iter().copied().max_by_key(|a| count(*a)).unwrap();
                (count(at), k, at)
            })
            .collect();
        best.sort_by_key(|b| (std::cmp::Reverse(b.0), b.1));
        for (p, r) in v {
            let kind = best.iter().filter(|b| b.0 > 1).find(|b| (place(&p.r, b.1) - b.2).abs() < 1.2).map_or(Align::Left, |b| kinds[b.1]);
            p.align = kind;
            match kind {
                Align::Right => (p.left, p.first, p.right) = (r[0], r[0], p.r[2]),
                Align::Center => {
                    let half = (mid(&p.r)[0] - r[0]).min(r[2] - mid(&p.r)[0]);
                    (p.left, p.first, p.right) = (mid(&p.r)[0] - half, mid(&p.r)[0] - half, mid(&p.r)[0] + half);
                }
                _ => (p.left, p.first, p.right) = (p.r[0], p.r[0], r[2]),
            }
        }
    }
}

struct Grid {
    lines: bool,
    xs: Vec<f32>,
    ys: Vec<f32>,
    cells: Vec<[usize; 4]>,
}

impl Grid {
    fn all(&self) -> Box4 {
        [self.xs[0], self.ys[0], self.xs[self.xs.len() - 1], self.ys[self.ys.len() - 1]]
    }

    fn area(&self, c: &[usize; 4]) -> Box4 {
        [self.xs[c[1]], self.ys[c[0]], self.xs[c[1] + c[3]], self.ys[c[0] + c[2]]]
    }
}

/// Values closer than this are the same line, as in double borders.
const SAME: f32 = 3.0;

fn cluster(mut v: Vec<f32>) -> Vec<f32> {
    v.sort_by(f32::total_cmp);
    let mut out: Vec<f32> = vec![];
    for x in v {
        if out.last().is_none_or(|l| x - l > SAME) {
            out.push(x);
        }
    }
    out
}

/// Find grids in the drawn lines, largest first.
fn grids(rules: &[Box4]) -> Vec<Grid> {
    // Maps and technical drawings hold far more lines than any table.
    if rules.len() > 6000 {
        return vec![];
    }
    let mut left: Vec<Box4> = rules.to_vec();
    let mut out = vec![];
    while let Some(first) = left.pop() {
        let mut group = vec![first];
        let mut i = 0;
        while i < group.len() {
            let g = group[i];
            left.retain(|r| {
                let hit = touch(&g, r, 2.0);
                if hit {
                    group.push(*r);
                }
                !hit
            });
            i += 1;
        }
        let (down, across): (Vec<Box4>, Vec<Box4>) = group.iter().partition(|r| r[3] - r[1] > r[2] - r[0]);
        if down.is_empty() || across.is_empty() {
            continue;
        }
        let all = group.iter().skip(1).fold(group[0], |a, b| join(&a, b));
        let xs = cluster(down.iter().map(|r| mid(r)[0]).chain([all[0], all[2]]).collect());
        let ys = cluster(across.iter().map(|r| mid(r)[1]).chain([all[1], all[3]]).collect());
        // Word allows 63 columns.
        if xs.len() < 2 || ys.len() < 2 || xs.len() > 64 || ys.len() > 400 {
            continue;
        }
        let (rows, cols) = (ys.len() - 1, xs.len() - 1);
        let right = |r: usize, c: usize| {
            let y = (ys[r] + ys[r + 1]) / 2.0;
            down.iter().any(|l| (mid(l)[0] - xs[c + 1]).abs() <= SAME && l[1] <= y && l[3] >= y)
        };
        let under = |r: usize, c: usize| {
            let x = (xs[c] + xs[c + 1]) / 2.0;
            across.iter().any(|l| (mid(l)[1] - ys[r + 1]).abs() <= SAME && l[0] <= x && l[2] >= x)
        };
        let mut taken = vec![false; rows * cols];
        let mut cells = vec![];
        for r in 0..rows {
            for c in 0..cols {
                if taken[r * cols + c] {
                    continue;
                }
                let (mut tall, mut wide) = (1, 1);
                while c + wide < cols && !taken[r * cols + c + wide] && !right(r, c + wide - 1) {
                    wide += 1;
                }
                while r + tall < rows && (c..c + wide).all(|k| !under(r + tall - 1, k) && !taken[(r + tall) * cols + k]) {
                    tall += 1;
                }
                for y in r..r + tall {
                    taken[y * cols + c..y * cols + c + wide].fill(true);
                }
                cells.push([r, c, tall, wide]);
            }
        }
        if cells.len() > 1 {
            out.push(Grid { lines: true, xs, ys, cells });
        }
    }
    let size = |g: &Grid| (g.xs[g.xs.len() - 1] - g.xs[0]) * (g.ys[g.ys.len() - 1] - g.ys[0]);
    out.sort_by(|a, b| size(b).total_cmp(&size(a)));
    out
}
