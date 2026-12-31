//! How a page is laid out: columns, lines, paragraphs, lists and alignment.
use crate::engine::Ch;
use crate::word::{Block, Book, Box4, Picture, Style, Table, inside, join, mid};

/// Stands for the number of the page in headers and footers.
pub const PAGE: char = '\u{E000}';

/// Text on one height, without wide gaps.
#[derive(Clone)]
pub struct Seg {
    pub r: Box4,
    /// Where the letters stand.
    pub base: f32,
    pub size: f32,
    pub text: Vec<Ch>,
    /// Its place in the file.
    pub order: usize,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Align {
    Left,
    Center,
    Right,
    Both,
}

/// Where text continues after a gap.
#[derive(Clone, Debug)]
pub struct Stop {
    pub x: f32,
    pub right: bool,
    pub dots: bool,
}

#[derive(Clone, Debug)]
pub struct Para {
    /// Text in one style each. A tab stands for a wide gap, and a soft hyphen for one at the end of a line.
    pub runs: Vec<(usize, String)>,
    pub r: Box4,
    pub size: f32,
    /// Where the first line stands, how many there are, and the distance between them.
    pub base: f32,
    pub lines: usize,
    pub pitch: f32,
    pub align: Align,
    /// The left and right side of the lines, and the left side of the first.
    pub left: f32,
    pub right: f32,
    pub first: f32,
    pub stops: Vec<Stop>,
    pub bullet: Option<char>,
    pub shade: Option<[u8; 3]>,
}

impl Para {
    #[cfg(test)]
    pub fn text(&self) -> String {
        self.runs.iter().map(|r| r.1.as_str()).collect::<String>().replace('\u{AD}', "").replace('\t', " ")
    }
}

/// Text side by side.
pub struct Columns {
    pub r: Box4,
    pub parts: Vec<Part>,
    /// Running text, as in a newspaper, and not separate boxes.
    pub paper: bool,
}

pub struct Part {
    pub r: Box4,
    pub blocks: Vec<Block>,
    pub fill: Option<[u8; 3]>,
}

pub enum Item {
    Seg(Seg),
    Picture(Picture),
    Table(Table),
    /// A level line.
    Rule(Box4, [u8; 3]),
}

impl Item {
    fn r(&self) -> Box4 {
        match self {
            Item::Seg(s) => s.r,
            Item::Picture(p) => p.r,
            Item::Table(t) => t.r,
            Item::Rule(r, _) => *r,
        }
    }

    /// Its height without the room that letters leave above and below.
    fn span(&self) -> [f32; 2] {
        match self {
            Item::Seg(s) => [s.base - s.size * 0.6, s.base + s.size * 0.08],
            i => [i.r()[1], i.r()[3]],
        }
    }

    fn seg(&self) -> Option<&Seg> {
        if let Item::Seg(s) = self { Some(s) } else { None }
    }
}

/// What the page has besides text: filled boxes and the dots of lists.
#[derive(Default)]
pub struct Around {
    pub fills: Vec<(Box4, [u8; 3])>,
    pub dots: Vec<(Box4, char)>,
}

fn blank(c: &Ch) -> bool {
    c.s.trim().is_empty()
}

/// The size that most letters have.
fn main_size<'a>(t: impl Iterator<Item = &'a Ch>, book: &Book) -> f32 {
    let mut sizes: Vec<(u32, usize)> = vec![];
    for c in t.filter(|c| !blank(c)) {
        let s = book.styles[c.look].half;
        match sizes.iter_mut().find(|o| o.0 == s) {
            Some(o) => o.1 += 1,
            None => sizes.push((s, 1)),
        }
    }
    sizes.iter().max_by_key(|s| (s.1, s.0)).map_or(10.0, |s| s.0 as f32 / 2.0)
}

fn base(c: &Ch) -> f32 {
    c.r[3] - (c.r[3] - c.r[1]) * 0.22 / 1.02
}

/// Cut text into pieces without wide gaps.
pub fn segs(t: &[Ch], book: &Book) -> Vec<Seg> {
    let mut out: Vec<Vec<Ch>> = vec![];
    let mut last: Option<Box4> = None;
    for c in t {
        if c.s == "\n" {
            last = None;
            continue;
        }
        if blank(c) {
            if let (Some(_), Some(o)) = (last, out.last_mut()) {
                o.push(c.clone());
            }
            continue;
        }
        let size = (c.r[3] - c.r[1]) / 1.02;
        match (last, out.last_mut()) {
            (Some(l), Some(o)) if c.r[0] - l[2] < size.max((l[3] - l[1]) / 1.02) && c.r[0] > l[0] - size * 0.3 => o.push(c.clone()),
            _ => out.push(vec![c.clone()]),
        }
        last = Some(c.r);
    }
    let mut segs: Vec<Seg> = vec![];
    for (order, mut text) in out.into_iter().enumerate() {
        while text.last().is_some_and(blank) {
            text.pop();
        }
        let r = text.iter().filter(|c| !blank(c)).fold(text[0].r, |a, c| join(&a, &c.r));
        let size = main_size(text.iter(), book);
        let own = |c: &&Ch| !blank(c) && (book.styles[c.look].half as f32 / 2.0 - size).abs() < 0.3;
        let base = text.iter().find(own).map_or(r[3], base);
        // Some programs draw letters twice to make them bolder.
        let again = |o: &Seg| {
            let same = (o.base - base).abs() < size * 0.12 && (o.r[0] - r[0]).abs() < size * 0.12 && (o.r[2] - r[2]).abs() < size * 0.15;
            same && o.text.len() == text.len() && o.text.iter().zip(&text).all(|(a, b)| a.s == b.s)
        };
        if !segs.iter().rev().take(40).any(again) {
            segs.push(Seg { r, base, size, text, order });
        }
    }
    segs
}

fn chars(s: &Seg) -> usize {
    s.text.iter().filter(|c| !blank(c)).count()
}

/// The strip between two columns, if these things stand in columns: read the left one first, then the right.
fn gutter(items: &[&Item], area: [f32; 2]) -> Result<f32, bool> {
    let mut sides: Vec<[f32; 2]> = items.iter().map(|i| [i.r()[0], i.r()[2]]).collect();
    sides.sort_by(|a, b| a[0].total_cmp(&b[0]));
    let mut sizes: Vec<f32> = items.iter().filter_map(|i| i.seg()).map(|s| s.size).collect();
    if sizes.is_empty() {
        return Err(true);
    }
    sizes.sort_by(f32::total_cmp);
    let size = sizes[sizes.len() / 2];
    let mut to = f32::MIN;
    let mut gaps = vec![];
    for s in sides {
        if to > f32::MIN && s[0] - to > (size * 0.7).max(6.0) {
            gaps.push((to + s[0]) / 2.0);
        }
        to = to.max(s[1]);
    }
    // Without a gap in the full width, more lines will not make one.
    if gaps.is_empty() {
        let from = items.iter().fold(f32::MAX, |a, i| a.min(i.r()[0]));
        let wide = area[1] - area[0];
        return Err(from > area[0] + wide * 0.1 || to < area[1] - wide * 0.1);
    }
    for x in gaps {
        let (a, b): (Vec<&&Item>, Vec<&&Item>) = items.iter().partition(|i| mid(&i.r())[0] < x);
        if columns(&a, &b, size) {
            return Ok(x);
        }
    }
    Err(true)
}

fn columns(a: &[&&Item], b: &[&&Item], size: f32) -> bool {
    struct Side {
        rows: usize,
        chars: usize,
        y: [f32; 2],
    }
    let side = |v: &[&&Item]| {
        let mut ys: Vec<f32> = v.iter().filter_map(|i| i.seg()).map(|s| s.base).collect();
        ys.sort_by(f32::total_cmp);
        let mut rows = !ys.is_empty() as usize + ys.windows(2).filter(|w| w[1] - w[0] > size * 0.4).count();
        let mut long: Vec<usize> = v.iter().filter_map(|i| i.seg()).map(chars).collect();
        long.sort_unstable();
        let solid = v.iter().filter(|i| matches!(i, Item::Picture(_) | Item::Table(_)));
        rows += solid.map(|i| ((i.r()[3] - i.r()[1]) / (size * 1.3)) as usize).sum::<usize>();
        let y = v.iter().filter(|i| !matches!(i, Item::Rule(..))).fold([f32::MAX, f32::MIN], |y, i| [y[0].min(i.span()[0]), y[1].max(i.span()[1])]);
        Side { rows, chars: long.get(long.len() / 2).copied().unwrap_or(0), y }
    };
    let (l, r) = (side(a), side(b));
    let least = l.rows.min(r.rows);
    if least < 2 {
        return false;
    }
    let both = l.y[1].min(r.y[1]) - l.y[0].max(r.y[0]);
    if both < (l.y[1] - l.y[0]).min(r.y[1] - r.y[0]) * 0.5 {
        return false;
    }
    // Columns are written one after the other. In rows, the file jumps back and forth.
    let mut order: Vec<(usize, bool)> = a.iter().filter_map(|i| i.seg()).map(|s| (s.order, false)).collect();
    order.extend(b.iter().filter_map(|i| i.seg()).map(|s| (s.order, true)));
    order.sort_unstable();
    let jumps = order.windows(2).filter(|w| w[0].1 != w[1].1).count();
    // One side may start or end well apart from the other.
    if (l.y[0] - r.y[0]).abs() > size * 6.0 && jumps > 1 {
        return false;
    }
    let texts = [a, b].iter().all(|v| v.iter().any(|i| i.seg().is_some()));
    if !texts {
        return true;
    }
    jumps <= 1 + least / 4 || (least >= 4 && l.chars >= 22 && r.chars >= 22)
}

/// Put things in reading order. `area` is the left and right side of the text around them.
pub fn arrange(mut items: Vec<Item>, area: [f32; 2], around: &Around, book: &mut Book, deep: usize) -> Vec<Block> {
    items.sort_by(|a, b| a.span()[0].total_cmp(&b.span()[0]));
    // Bands are parted by empty strips across the whole width.
    let mut bands: Vec<Vec<Item>> = vec![];
    let mut to = f32::MIN;
    for i in items {
        let [a, b] = i.span();
        if bands.is_empty() || a > to {
            bands.push(vec![]);
        }
        to = to.max(b);
        bands.last_mut().unwrap().push(i);
    }
    let mut out = vec![];
    let mut plain: Vec<Item> = vec![];
    let mut at = 0;
    while at < bands.len() {
        let mut best = None;
        if deep < 4 {
            let mut all: Vec<&Item> = vec![];
            for (k, b) in bands.iter().enumerate().skip(at) {
                all.extend(b);
                match gutter(&all, area) {
                    Ok(x) => best = Some((k + 1, x)),
                    Err(true) => {}
                    Err(false) => break,
                }
            }
        }
        let Some((mut end, x)) = best else {
            plain.append(&mut bands[at]);
            at += 1;
            continue;
        };
        let left = |b: &Vec<Item>| b.iter().any(|i| mid(&i.r())[0] < x);
        let right = |b: &Vec<Item>| b.iter().any(|i| mid(&i.r())[0] >= x);
        // Short lines before or after the columns are not part of them.
        let sides = bands[at..end].iter().flatten().fold([[f32::MAX, f32::MIN]; 2], |mut s, i| {
            let k = (mid(&i.r())[0] >= x) as usize;
            s[k] = [s[k][0].min(i.r()[0]), s[k][1].max(i.r()[2])];
            s
        });
        let short = |b: &Vec<Item>| {
            b.iter().all(|i| {
                let s = sides[(mid(&i.r())[0] >= x) as usize];
                i.seg().is_some() && i.r()[2] < s[0] + (s[1] - s[0]) * 0.75
            })
        };
        let low = |b: &Vec<Item>| b.iter().fold(f32::MIN, |y, i| y.max(i.span()[1]));
        let high = |b: &Vec<Item>| b.iter().fold(f32::MAX, |y, i| y.min(i.span()[0]));
        let size = |b: &Vec<Item>| b.iter().filter_map(|i| i.seg()).map(|s| s.size).fold(6.0, f32::max);
        if let Some(k) = (at + 1..end).rev().take_while(|k| !(left(&bands[*k]) && right(&bands[*k]))).last() {
            let apart = |k: &usize| high(&bands[*k]) - low(&bands[*k - 1]) > size(&bands[*k]) * 1.3 && bands[*k..end].iter().all(short);
            end = (k..end).find(apart).unwrap_or(end);
        }
        let mut from = at;
        while from + 1 < end && !(left(&bands[from]) && right(&bands[from])) && short(&bands[from]) && high(&bands[from + 1]) - low(&bands[from]) > size(&bands[from]) * 1.3 {
            from += 1;
        }
        for b in &mut bands[at..from] {
            plain.append(b);
        }
        out.extend(flow(std::mem::take(&mut plain), area, around, book, deep));
        let (a, b): (Vec<Item>, Vec<Item>) = bands[from..end].iter_mut().flat_map(std::mem::take).partition(|i| mid(&i.r())[0] < x);
        out.push(Block::Columns(side_by_side(a, b, around, book, deep)));
        at = end;
    }
    out.extend(flow(plain, area, around, book, deep));
    out
}

fn side_by_side(a: Vec<Item>, b: Vec<Item>, around: &Around, book: &mut Book, deep: usize) -> Columns {
    let mut parts: Vec<Part> = vec![];
    let mut running = true;
    let both = [&a, &b].map(|v| v.iter().skip(1).fold(v[0].r(), |r, i| join(&r, &i.r())));
    for (n, v) in [a, b].into_iter().enumerate() {
        let (r, other) = (both[n], both[1 - n]);
        let holds = |f: &Box4| f[0] <= r[0] + 2.0 && f[2] >= r[2] - 2.0 && f[1] <= r[1] + 3.0 && f[3] >= r[3] - 3.0;
        // The smallest box around it, if it is not around everything.
        let all = |f: &Box4| f[0] <= other[0] + 2.0 && f[2] >= other[2] - 2.0;
        let fill = around.fills.iter().filter(|f| holds(&f.0) && !all(&f.0)).min_by(|a, b| size(&a.0).total_cmp(&size(&b.0)));
        let mut long: Vec<usize> = v.iter().filter_map(|i| i.seg()).map(chars).collect();
        long.sort_unstable();
        let typical = long.get(long.len() / 2).copied().unwrap_or(0);
        running &= typical >= 20 && long.len() >= 6 && fill.is_none();
        let (r, fill) = fill.map_or((r, None), |f| (f.0, Some(f.1)));
        let text = v.iter().fold([f32::MAX, f32::MIN], |s, i| [s[0].min(i.r()[0]), s[1].max(i.r()[2])]);
        let mut blocks = arrange(v, text, around, book, deep + 1);
        match (parts.len(), &mut blocks[..]) {
            // Three columns are found one after the other.
            (1, [Block::Columns(c)]) if c.paper == running || !running => {
                running &= c.paper;
                parts.append(&mut c.parts);
            }
            _ => {
                running &= !blocks.iter().any(|b| matches!(b, Block::Columns(_)));
                parts.push(Part { r, blocks, fill });
            }
        }
    }
    // A box and what stands beside it must not overlap.
    for i in 1..parts.len() {
        if parts[i].r[0] < parts[i - 1].r[2] {
            let x = if parts[i].fill.is_some() { parts[i].r[0] } else { parts[i - 1].r[2] };
            (parts[i].r[0], parts[i - 1].r[2]) = (x, x);
        }
    }
    for p in &mut parts {
        p.r[2] = p.r[2].max(p.r[0] + 1.0);
    }
    let wide: Vec<f32> = parts.iter().map(|p| p.r[2] - p.r[0]).collect();
    let even = wide.iter().fold(f32::MIN, |a, b| a.max(*b)) < wide.iter().fold(f32::MAX, |a, b| a.min(*b)) * 1.35;
    let r = parts.iter().skip(1).fold(parts[0].r, |a, p| join(&a, &p.r));
    Columns { r, parts, paper: running && even }
}

pub fn size(r: &Box4) -> f32 {
    (r[2] - r[0]) * (r[3] - r[1])
}

struct Line {
    r: Box4,
    base: f32,
    size: f32,
    text: Vec<Ch>,
    stops: Vec<Stop>,
    bullet: Option<char>,
    /// The left side of the text without the dot or number in front.
    inner: f32,
}

impl Line {
    fn plain(&self) -> String {
        self.text.iter().map(|c| c.s.as_str()).collect()
    }

    fn all(&self, book: &Book, f: impl Fn(&Style) -> bool) -> bool {
        self.text.iter().filter(|c| !blank(c)).all(|c| f(&book.styles[c.look]))
    }

    /// The width of its first word, with the space before it.
    fn word(&self) -> f32 {
        let mut it = self.text.iter().skip_while(|c| blank(c)).take_while(|c| !blank(c));
        let Some(a) = it.next() else { return 0.0 };
        it.last().unwrap_or(a).r[2] - a.r[0] + self.size * 0.2
    }
}

/// Lines from pieces of text, from top to bottom.
fn lines(mut v: Vec<Seg>, area: [f32; 2], around: &Around, book: &mut Book) -> Vec<Line> {
    v.sort_by(|a, b| a.base.total_cmp(&b.base));
    let mut rows: Vec<Vec<Seg>> = vec![];
    for s in v {
        // Small raised letters belong to the line below them.
        let fits = |o: &Seg| {
            let beside = s.r[0] >= o.r[2] - o.size * 0.3 || s.r[2] <= o.r[0] + o.size * 0.3;
            let near = if o.size.min(s.size) < o.size.max(s.size) * 0.85 { 0.5 } else { 0.3 };
            beside && (s.base - o.base).abs() < o.size.max(s.size) * near
        };
        match rows.last_mut().filter(|r| r.iter().all(fits)) {
            Some(r) => r.push(s),
            None => rows.push(vec![s]),
        }
    }
    rows.into_iter().map(|r| line(r, area, around, book)).collect()
}

fn line(mut v: Vec<Seg>, area: [f32; 2], around: &Around, book: &mut Book) -> Line {
    v.sort_by(|a, b| a.r[0].total_cmp(&b.r[0]));
    let r = v.iter().skip(1).fold(v[0].r, |a, s| join(&a, &s.r));
    let size = main_size(v.iter().flat_map(|s| &s.text), book);
    let base_of = v.iter().find(|s| (s.size - size).abs() < 0.3).map_or(v[0].base, |s| s.base);
    let mut text: Vec<Ch> = vec![];
    let mut stops: Vec<Stop> = vec![];
    let count = v.len();
    let mut leader = false;
    // Dots that stand far apart are pieces of their own.
    let alone = |s: &Seg| s.text.iter().all(|c| matches!(c.s.as_str(), "." | " "));
    let far: Vec<bool> = (0..count).map(|i| {
        let near = (0..i).rev().take_while(|k| alone(&v[*k])).count() + (i..count).take_while(|k| alone(&v[*k])).count();
        alone(&v[i]) && near >= 4
    }).collect();
    for (i, s) in v.into_iter().enumerate() {
        if far[i] {
            leader = true;
            continue;
        }
        let mut t = s.text;
        // A row of dots leads the eye to a number on the right.
        let dot = |c: &Ch| matches!(c.s.as_str(), "." | "·" | "…" | " ");
        let dots = |t: &[Ch]| t.iter().filter(|c| !blank(c)).count() >= 4 && t.iter().all(dot);
        if dots(&t) {
            leader = true;
            continue;
        }
        let mut tail = vec![];
        let mut ended = false;
        if let Some(a) = (0..t.len()).find(|a| dot(&t[*a]) && dots(&t[*a..*a + t[*a..].iter().take_while(|c| dot(c)).count()])) {
            let b = a + t[a..].iter().take_while(|c| dot(c)).count();
            tail = t.split_off(a);
            tail.drain(..b - a);
            ended = tail.iter().all(blank);
        }
        if let Some(last) = text.iter().rev().find(|c| !blank(c)).map(|c| c.r[2]) {
            let gap = s.r[0] - last;
            // Justified lines have wide spaces, and lists a gap after the number.
            let number = i == 1 && text.iter().filter(|c| !blank(c)).count() <= 6;
            let c = if leader || gap > size * 1.8 || (number && gap > size * 0.9) { "\t" } else { " " };
            if c == "\t" {
                let right = i + 1 == count && (s.r[2] - area[1]).abs() < 3.0 && gap > size * 2.5 || leader;
                stops.push(Stop { x: if right { s.r[2] } else { s.r[0] }, right, dots: leader });
            }
            let look = text.last().unwrap().look;
            text.push(Ch { s: c.into(), r: [last, s.r[1], last, s.r[3]], look });
        }
        leader = false;
        text.append(&mut t);
        if let (Some(from), Some(to)) = (tail.iter().position(|c| !blank(c)), tail.last()) {
            stops.push(Stop { x: to.r[2], right: true, dots: true });
            let look = tail[from].look;
            text.push(Ch { s: "\t".into(), r: tail[from].r, look });
            text.extend(tail.drain(from..));
        }
        leader |= ended;
    }
    // Raised and lowered numbers.
    for c in text.iter_mut().filter(|c| !blank(c)) {
        let s = &book.styles[c.look];
        let (own, off) = (s.half as f32 / 2.0, base_of - base(c));
        let raise = if own > size * 0.86 { 0 } else if off > size * 0.15 { 1 } else if off < size * -0.06 { -1 } else { 0 };
        if raise != 0 {
            let s = Style { raise, half: (size * 2.0).round() as u32, ..s.clone() };
            c.look = book.style(s);
        }
    }
    let mut l = Line { r, base: base_of, size, inner: r[0], text, stops, bullet: None };
    bullet(&mut l, around);
    l
}

/// Find the dot or number in front of a line.
fn bullet(l: &mut Line, around: &Around) {
    let near = |d: &Box4| {
        let c = mid(d);
        c[1] > l.base - l.size * 0.75 && c[1] < l.base + l.size * 0.05 && d[2] <= l.r[0] && l.r[0] - d[2] < l.size * 2.6
    };
    if let Some((d, c)) = around.dots.iter().find(|d| near(&d.0) && (d.0[2] - d.0[0]) < l.size * 0.7) {
        l.bullet = Some(*c);
        l.r[0] = d[0];
        return;
    }
    let mut it = l.text.iter().enumerate().filter(|(_, c)| !blank(c));
    let (Some((i, a)), Some((k, b))) = (it.next(), it.next()) else { return };
    let gap = b.r[0] - a.r[2];
    let kind = match a.s.as_str() {
        "•" | "●" | "\u{F0B7}" | "∙" | "⦁" => '•',
        "◦" | "○" | "⚬" => '◦',
        "▪" | "■" | "\u{F0A7}" => '▪',
        "□" | "\u{F0A8}" | "\u{F071}" => '□',
        "‣" | "►" | "▶" | "➢" | "\u{F0D8}" => '➢',
        "✓" | "✔" | "\u{F0FC}" => '✓',
        "–" | "-" | "—" if gap > l.size * 0.25 => '–',
        "o" if gap > l.size * 0.8 => '◦',
        _ => {
            // Numbers and letters stay as they are.
            let s: String = l.text[i..].iter().map(|c| c.s.as_str()).take_while(|s| !s.trim().is_empty()).collect();
            let n = l.text[i..].iter().take_while(|c| !blank(c)).count();
            let plain = n <= 6 && s.starts_with(|c: char| c.is_ascii_digit()) && s.chars().all(|c| c.is_ascii_digit() || c == '.');
            if let Some(c) = l.text[i + n..].iter().find(|c| !blank(c))
                && (numbered(&s) || plain && c.r[0] - l.text[i + n - 1].r[2] > l.size * 0.55)
            {
                l.inner = c.r[0];
            }
            return;
        }
    };
    if l.text[i + 1..k].is_empty() && gap < l.size * 0.15 {
        return;
    }
    l.bullet = Some(kind);
    l.inner = b.r[0];
    if l.text[i + 1..k].iter().any(|c| c.s == "\t") && !l.stops.is_empty() {
        l.stops.remove(0);
    }
    l.text.drain(..k);
}

/// Whether this is the number of an entry, such as 1. or (a).
fn numbered(s: &str) -> bool {
    let Some(b) = s.strip_suffix(['.', ')']) else { return false };
    let b = b.strip_prefix('(').unwrap_or(b);
    !b.is_empty() && b.len() <= 6 && (b.chars().all(|c| c.is_ascii_digit() || c == '.') || b.len() == 1 && b.chars().all(char::is_alphabetic) || b.len() <= 4 && b.chars().all(|c| "ivx".contains(c)))
}

/// Paragraphs, with pictures, tables and lines between them, from top to bottom.
pub fn flow(items: Vec<Item>, area: [f32; 2], around: &Around, book: &mut Book, deep: usize) -> Vec<Block> {
    let (mut v, mut rest) = (vec![], vec![]);
    for i in items {
        match i {
            Item::Seg(s) => v.push(s),
            Item::Picture(p) => rest.push(Block::Picture(p)),
            Item::Table(t) => rest.push(Block::Table(t)),
            Item::Rule(r, c) => rest.push(Block::Rule(r, c)),
        }
    }
    if deep > 0 {
        // Inside a column, tables have not been looked for yet.
        let (tables, left) = crate::word::aligned_tables(v, around, book);
        v = left;
        rest.extend(tables.into_iter().map(Block::Table));
    }
    rest.sort_by(|a, b| a.area()[1].total_cmp(&b.area()[1]));
    let ls = lines(v, area, around, book);
    let mut out = vec![];
    let mut chunk = vec![];
    let mut rest = rest.into_iter().peekable();
    for l in ls {
        while rest.peek().is_some_and(|b| if matches!(b, Block::Rule(..)) { b.area()[1] < l.base - l.size * 0.3 } else { b.area()[1] < l.r[1] + l.size * 0.3 }) {
            out.extend(paragraphs(std::mem::take(&mut chunk), area, around, book).into_iter().map(Block::Text));
            out.extend(rest.next());
        }
        chunk.push(l);
    }
    out.extend(paragraphs(chunk, area, around, book).into_iter().map(Block::Text));
    out.extend(rest);
    out
}

/// The value that occurs most often, give or take a little.
fn usual(v: &[f32], near: f32) -> Option<f32> {
    let count = |x: f32| v.iter().filter(|y| (**y - x).abs() < near).count();
    v.iter().copied().max_by_key(|x| count(*x))
}

/// Join lines that belong to one paragraph.
fn paragraphs(ls: Vec<Line>, area: [f32; 2], around: &Around, book: &Book) -> Vec<Para> {
    if ls.is_empty() {
        return vec![];
    }
    let same = |a: &Line, b: &Line| (a.size - b.size).abs() < a.size * 0.08;
    let step = |i: usize| ls[i].base - ls[i - 1].base;
    let steps: Vec<f32> = (1..ls.len()).filter(|i| same(&ls[*i], &ls[*i - 1]) && step(*i) < ls[*i].size * 1.9 && step(*i) > ls[*i].size * 0.7).map(step).collect();
    let pitch = usual(&steps, 0.6);

    // Text can be narrower than its column. Then the lines themselves show where it ends.
    let mut edge = vec![area[1]; ls.len()];
    let mut from = 0;
    for i in 1..=ls.len() {
        let on = i < ls.len() && same(&ls[i], &ls[i - 1]) && step(i) < pitch.map_or(ls[i].size * 1.9, |p| p * 1.3) && ls[i].bullet.is_none() && (ls[i].inner - ls[i - 1].inner).abs() < ls[i].size * 3.0;
        if on {
            continue;
        }
        let part = &ls[from..i];
        let right = part.iter().fold(f32::MIN, |a, l| a.max(l.r[2]));
        let left = part.iter().fold(f32::MAX, |a, l| a.min(l.inner));
        let full = |by: f32| part.iter().filter(|l| right - l.r[2] < (right - left) * by).count();
        let long = part.iter().map(|l| l.text.len()).sum::<usize>() / part.len();
        // Running text fills most of its lines. A list of names does not.
        if part.len() >= 3 && ((full(0.01) + 1 >= part.len() && long >= 12) || (full(0.15) * 4 >= part.len() * 3 && long >= 28)) {
            edge[from..i].fill(right);
        }
        from = i;
    }
    // Where many lines of the page end, others end too.
    let ends: Vec<f32> = ls.iter().filter(|l| l.text.len() > 20).map(|l| l.r[2]).collect();
    if let Some(u) = usual(&ends, 1.0).filter(|u| ends.iter().filter(|e| (**e - u).abs() < 1.0).count() >= (ls.len() / 5).max(4)) {
        for (e, l) in edge.iter_mut().zip(&ls).filter(|(e, l)| **e == area[1] && l.r[2] < u + 2.0) {
            *e = u.max(l.r[2]);
        }
    }

    // A line that starts where its neighbor does is only by chance in the middle.
    let beside = |i: usize, k: usize| ls.get(k).is_some_and(|o| (o.r[0] - ls[i].r[0]).abs() < 1.0 && (o.r[2] - ls[i].r[2]).abs() > 3.0);
    let centered = |i: usize| {
        let l = &ls[i];
        let off = (l.r[0] + l.r[2]) - (area[0] + area[1]);
        l.r[0] - area[0] > l.size && off.abs() < 5.0 && l.stops.is_empty() && !beside(i, i + 1) && !(i > 0 && beside(i, i - 1))
    };
    let rows = |l: &Line| !l.stops.is_empty() && l.stops.iter().any(|s| s.x > l.inner + 1.0);
    let mut groups: Vec<Vec<usize>> = vec![];
    for (i, l) in ls.iter().enumerate() {
        let joins = i > 0 && {
            let g = groups.last().unwrap();
            let (p, first) = (&ls[i - 1], &ls[g[0]]);
            let step = step(i);
            let even = match (g.len(), pitch) {
                (1, Some(u)) => step < u * 1.12,
                (1, None) => step < l.size * 1.75,
                _ => (step - (p.base - ls[g[g.len() - 2]].base)).abs() < l.size * 0.25,
            };
            let mid_both = centered(i - 1) && centered(i);
            let room = if mid_both { (area[1] - area[0]) - (p.r[2] - p.r[0]) } else { edge[i - 1] - p.r[2] };
            let full = room < l.word() + 0.5;
            // Where the text of this paragraph starts, after its first line.
            let start = if g.len() > 1 { p.r[0] } else { first.inner };
            let hangs = g.len() == 1 && first.bullet.is_none() && first.inner == first.r[0] && ls.get(i + 1).is_some_and(|n| (n.r[0] - l.r[0]).abs() < 1.5 && same(n, l)) && l.r[0] - p.r[0] < l.size * 5.0;
            let shift = l.r[0] - start;
            let straight = mid_both || shift.abs() < l.size * 0.6 || (g.len() == 1 && shift < 0.0 && first.r[0] - l.r[0] < l.size * 4.5 && first.bullet.is_none()) || (hangs && shift > 0.0);
            let bold = p.all(book, |s| s.bold) != l.all(book, |s| s.bold) && p.all(book, |s| s.bold) || (l.all(book, |s| s.bold) && !p.all(book, |s| s.bold) && l.text.len() > 3 && !full);
            let number = l.inner > l.r[0] && first.inner > first.r[0] && first.bullet.is_none();
            // Numbered lines, and words below each other, are no running text.
            let count = |l: &Line| l.plain().split_whitespace().next().and_then(|w| w.trim_end_matches(['.', ')', ':']).parse::<u32>().ok());
            let number = number || matches!((count(p), count(l)), (Some(a), Some(b)) if a.checked_add(1) == Some(b));
            let number = number || (g.len() == 1 && !mid_both && !p.text.iter().any(blank));
            same(p, l) && even && step > 0.0 && full && straight && !bold && l.bullet.is_none() && !number && !rows(l) && !rows(p)
        };
        if joins {
            groups.last_mut().unwrap().push(i);
        } else {
            groups.push(vec![i]);
        }
    }

    let mut out: Vec<Para> = vec![];
    for g in groups {
        let v: Vec<&Line> = g.iter().map(|i| &ls[*i]).collect();
        let first = v[0];
        let r = v.iter().skip(1).fold(first.r, |a, l| join(&a, &l.r));
        let right = edge[g[0]];
        let ends = &v[..v.len() - 1];
        let align = if first.bullet.is_none() && g.iter().all(|i| centered(*i)) {
            Align::Center
        } else if !ends.is_empty() && ends.iter().all(|l| (l.r[2] - right).abs() < 1.6) && (ends.len() > 1 || justified(&ls, &edge)) {
            Align::Both
        } else if first.bullet.is_none() && first.stops.is_empty() && v.iter().all(|l| (l.r[2] - area[1]).abs() < 2.0 && l.r[0] - area[0] > (area[1] - area[0]) * 0.3) {
            Align::Right
        } else {
            Align::Left
        };
        let lined = |look: usize| (book.styles[look].under, book.styles[look].strike, book.styles[look].link);
        let mut runs: Vec<(usize, String)> = vec![];
        // Spaces in typewriter type are wide, so next to other type they take its width.
        let mono = |look: usize| book.styles[look].face.is_some_and(|f| book.faces.get(f).is_some_and(|f| f.mono));
        let mut space: Option<(usize, String)> = None;
        let mut put = |look: usize, s: &str| {
            if s.trim().is_empty() && s != "\t" && !runs.is_empty() {
                space.get_or_insert((look, String::new())).1.push_str(s);
                return;
            }
            let mut text = s.to_string();
            if let (Some((own, gap)), Some(o)) = (space.take(), runs.last_mut()) {
                if o.0 != look && lined(o.0) != lined(own) && lined(look) != lined(own) {
                    runs.push((own, gap));
                } else if lined(o.0) == lined(own) && (o.0 == look || !mono(o.0) || lined(look) != lined(own)) {
                    o.1.push_str(&gap);
                } else {
                    text = gap + s;
                }
            }
            match runs.last_mut() {
                Some(o) if o.0 == look => o.1.push_str(&text),
                _ => runs.push((look, text)),
            }
        };
        for (k, l) in v.iter().enumerate() {
            let from = l.text.iter().position(|c| !blank(c)).unwrap_or(0);
            let end = l.text.iter().rposition(|c| !blank(c)).map_or(0, |e| e + 1);
            let next = v.get(k + 1).map(|n| n.plain().trim_start().chars().next().unwrap_or(' '));
            // The text of a list starts at the same place in every entry.
            let number = if k == 0 && align != Align::Center && first.bullet.is_none() && first.inner > first.r[0] { l.text[from..end].iter().position(blank).unwrap_or(0) } else { 0 };
            let mut skip = false;
            for (n, c) in l.text[from.min(end)..end].iter().enumerate() {
                if number > 0 && n >= number && blank(c) && (n == number || skip) {
                    if n == number {
                        put(c.look, "\t");
                    }
                    skip = true;
                    continue;
                }
                skip = false;
                let last = from + n + 1 == end;
                let hyphen = matches!(c.s.as_str(), "-" | "\u{AD}" | "\u{2010}");
                if last && hyphen && end - from > 1 && next.is_some_and(char::is_lowercase) {
                    put(c.look, "\u{AD}");
                } else if last && next.is_some() {
                    put(c.look, &c.s);
                    put(c.look, " ");
                } else {
                    put(c.look, if c.s == "\u{AD}" { "-" } else { &c.s });
                }
            }
        }
        let own = v.windows(2).map(|w| w[1].base - w[0].base).sum::<f32>() / (v.len() - 1).max(1) as f32;
        let above = out.last().map(|p: &Para| first.base - (p.base + p.pitch * (p.lines - 1) as f32));
        let natural = first.size * 1.2;
        let pitch = match above {
            _ if v.len() > 1 => own,
            Some(a) if a > first.size * 0.85 && a < natural * 1.15 => a,
            _ => natural,
        };
        let body = &v[(v.len() > 1) as usize..];
        let left = body.iter().fold(f32::MAX, |a, l| a.min(if v.len() > 1 { l.r[0] } else { l.inner }));
        let (left, start) = if first.inner > first.r[0] && (left - first.inner).abs() < first.size { (first.inner, first.r[0]) } else { (left, first.r[0]) };
        let mut stops = first.stops.clone();
        if align != Align::Center && first.bullet.is_none() && first.inner > first.r[0] && !stops.iter().any(|s| (s.x - first.inner).abs() < 1.0) {
            stops.insert(0, Stop { x: first.inner, right: false, dots: false });
        }
        let middle = [r[0].max(area[0]), first.base - first.size * 0.35];
        let shade = around.fills.iter().filter(|f| inside(middle, &f.0) && inside([r[2] - 1.0, middle[1]], &f.0)).min_by(|a, b| size(&a.0).total_cmp(&size(&b.0))).map(|f| f.1);
        out.push(Para { runs, r, size: first.size, base: first.base, lines: v.len(), pitch, align, left, right, first: start, stops, bullet: first.bullet, shade });
    }
    out
}

/// Whether most lines here end at the same place, as justified text does.
fn justified(ls: &[Line], edge: &[f32]) -> bool {
    let n = ls.iter().zip(edge).filter(|(l, e)| (l.r[2] - *e).abs() < 1.6).count();
    n >= 3 && n * 2 >= ls.len()
}
