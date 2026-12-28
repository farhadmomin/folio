//! PDF pages to Word: paragraphs, pictures, drawings, and tables, with or without lines.
use crate::convert::{encode_jpeg, paragraphs, xml, zip};
use crate::engine::{self, Ch, Shape4};
use hayro::RenderCache;
use hayro::hayro_interpret::hayro_syntax::page::Page;
use image::{ImageFormat, RgbImage};
use std::fmt::Write;
use std::io::Cursor;

type Box4 = [f32; 4];

pub struct Picture {
    pub r: Box4,
    pub ext: &'static str,
    pub data: Vec<u8>,
}

pub struct Cell {
    /// Row, column, and how many of each it covers.
    pub at: [usize; 4],
    pub blocks: Vec<Block>,
}

pub struct Table {
    pub r: Box4,
    pub columns: Vec<f32>,
    pub rows: usize,
    /// Whether the page draws lines around the cells.
    pub lines: bool,
    pub cells: Vec<Cell>,
}

pub enum Block {
    Text(String, f32, Box4),
    Picture(Picture),
    Table(Table),
}

impl Block {
    fn area(&self) -> Box4 {
        match self {
            Block::Text(_, _, r) => *r,
            Block::Picture(p) => p.r,
            Block::Table(t) => t.r,
        }
    }
}

pub struct Sheet {
    pub size: [f32; 2],
    pub blocks: Vec<Block>,
    /// The page is one big picture without text, as in a scan before OCR.
    pub scan: bool,
}

fn mid(r: &Box4) -> [f32; 2] {
    [(r[0] + r[2]) / 2.0, (r[1] + r[3]) / 2.0]
}

fn inside(p: [f32; 2], r: &Box4) -> bool {
    p[0] >= r[0] && p[0] < r[2] && p[1] >= r[1] && p[1] < r[3]
}

fn touch(a: &Box4, b: &Box4, gap: f32) -> bool {
    a[0] <= b[2] + gap && b[0] <= a[2] + gap && a[1] <= b[3] + gap && b[1] <= a[3] + gap
}

fn join(a: &Box4, b: &Box4) -> Box4 {
    [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])]
}

/// Read one page.
pub fn sheet<'a>(p: &'a Page<'a>, cache: &RenderCache<'a>) -> Sheet {
    let (w, h) = p.render_dimensions();
    let found = engine::scan(p);
    let has_text = found.text.iter().filter(|c| !c.s.trim().is_empty()).count() > 15;
    let covers = |r: &Box4| (r[2] - r[0]) * (r[3] - r[1]) > w * h * 0.7;
    // Behind text, a page-sized picture is a scan or a background.
    let mut areas = found.pictures;
    let scan = !has_text && areas.iter().any(covers);
    if has_text {
        areas.retain(|r| !covers(r));
    }
    let mut grids = tables(&found.text, &found.rules, &found.shapes);
    let labels = runs(&found.text);
    let drawn = drawings(&found.shapes, &labels, &grids, [w, h]);
    areas.extend(&drawn);
    let mut areas = merge(areas);
    areas.retain(|r| r[2] - r[0] >= 8.0 && r[3] - r[1] >= 8.0 && !(has_text && covers(r) && !drawn.iter().any(|d| touch(d, r, 0.0))));
    let pictures = if areas.is_empty() { vec![] } else { cut(p, cache, &areas, w.max(h)) };
    // Labels are part of the drawing now. Long texts stay in the document too.
    let mut hidden = vec![false; found.text.len()];
    for p in pictures.iter().filter(|p| drawn.iter().any(|d| touch(d, &p.r, 0.0))) {
        let within: Vec<&Run> = labels.iter().filter(|l| holds(&p.r, &l.r)).collect();
        if within.iter().map(|l| l.n).sum::<usize>() <= 600 {
            within.iter().for_each(|l| hidden[l.from..l.to].fill(true));
        }
    }
    let text = pick(&found.text, |i| !hidden[i]);
    let more = aligned(&text, &grids);
    grids.extend(more);
    Sheet { size: [w, h], blocks: blocks(text, pictures, grids), scan }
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
            return vec![];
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
fn cut<'a>(p: &'a Page<'a>, cache: &RenderCache<'a>, areas: &[Box4], longest: f32) -> Vec<Picture> {
    let scale = (200.0f32 / 72.0).min(8000.0 / longest);
    let (w, h, px) = engine::raster(p, cache, scale);
    let mut out = vec![];
    for r in areas {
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
        out.push(Picture { r: *r, ext, data });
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
            let r = p.r;
            out.push(Ch { s: if same { " " } else { "\n" }.into(), r });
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
            Some(o) if mid(&r)[1] - mid(&runs[o.runs[0]].r)[1] < (r[3] - r[1]) * 0.3 => {
                o.r = join(&o.r, &r);
                o.runs.push(i);
            }
            _ => rows.push(Row { r, runs: vec![i] }),
        }
    }
    for o in &mut rows {
        o.runs.sort_by(|a, b| runs[*a].r[0].total_cmp(&runs[*b].r[0]));
    }
    let mut out = vec![];
    let mut at = 0;
    while at < rows.len() {
        let mut best: Option<(usize, usize, Grid)> = None;
        let mut end = at + 1;
        // Long tables only need to be looked at up to a page of rows.
        while rows[at].runs.len() > 1 && end < rows.len() && end - at < 200 {
            let (a, b) = (&rows[end - 1], &rows[end]);
            let high = (a.r[3] - a.r[1]).min(b.r[3] - b.r[1]);
            // A large gap or a line of running text ends the table.
            if b.r[1] - a.r[3] > high * 1.8 || (b.runs.len() == 1 && runs[b.runs[0]].n > 60) {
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

fn blocks(text: Vec<Ch>, mut pictures: Vec<Picture>, grids: Vec<Grid>) -> Vec<Block> {
    let mut used = vec![false; text.len()];
    let mut tables = vec![];
    for g in grids {
        let mut owner = vec![None; text.len()];
        for (i, c) in text.iter().enumerate().filter(|(i, _)| !used[*i]) {
            owner[i] = g.cells.iter().position(|a| inside(mid(&c.r), &g.area(a)));
        }
        let mut cells = vec![];
        for (k, at) in g.cells.iter().enumerate() {
            let (own, rest) = pictures.into_iter().partition(|p| inside(mid(&p.r), &g.area(at)));
            pictures = rest;
            cells.push(Cell { at: *at, blocks: flow(&pick(&text, |i| owner[i] == Some(k)), own, vec![], Some(if g.lines { g.area(at)[2] } else { 0.0 })) });
        }
        for (u, o) in used.iter_mut().zip(&owner) {
            *u |= o.is_some();
        }
        tables.push(Table {
            r: g.all(),
            columns: g.xs.windows(2).map(|w| w[1] - w[0]).collect(),
            rows: g.ys.len() - 1,
            lines: g.lines,
            cells,
        });
    }
    flow(&pick(&text, |i| !used[i]), pictures, tables, None)
}

/// Paragraphs in the order of the file, with pictures and tables placed between them.
fn flow(text: &[Ch], pictures: Vec<Picture>, tables: Vec<Table>, edge: Option<f32>) -> Vec<Block> {
    let mut out: Vec<Block> = paragraphs(text, edge).into_iter().map(|(s, size, r)| Block::Text(s, size, r)).collect();
    let mut rest: Vec<Block> = pictures.into_iter().map(Block::Picture).chain(tables.into_iter().map(Block::Table)).collect();
    rest.sort_by(|a, b| a.area()[1].total_cmp(&b.area()[1]));
    for b in rest {
        let r = b.area();
        // Only text in the same column says where this belongs.
        let near = |o: &Block| o.area()[0] < r[2] && o.area()[2] > r[0];
        let above = out.iter().rposition(|o| near(o) && mid(&o.area())[1] <= mid(&r)[1]);
        let below = || {
            let v = out.iter().enumerate().filter(|(_, o)| near(o));
            v.min_by(|a, b| a.1.area()[1].total_cmp(&b.1.area()[1])).map(|(i, _)| i)
        };
        let at = above.map(|i| i + 1).or_else(below).unwrap_or(out.len());
        out.insert(at, b);
    }
    out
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

const MARGIN: f32 = 54.0;

struct Writer {
    body: String,
    media: Vec<(String, Vec<u8>)>,
    links: String,
    /// Space between the margins.
    room: [f32; 2],
}

impl Writer {
    fn blocks(&mut self, blocks: Vec<Block>, width: f32, mut new_page: bool, after: u32) {
        let mut after_table = false;
        for b in blocks {
            let table = matches!(b, Block::Table(_));
            // Word joins tables that have nothing between them.
            if table && (new_page || after_table) {
                self.gap(new_page);
                new_page = false;
            }
            let start = if std::mem::take(&mut new_page) { "<w:pageBreakBefore/>" } else { "" };
            match b {
                Block::Text(s, size, _) => {
                    let half = (size * 2.0).round().clamp(12.0, 144.0);
                    let _ = write!(
                        self.body,
                        "<w:p><w:pPr>{start}<w:spacing w:after=\"{after}\"/></w:pPr><w:r><w:rPr><w:sz w:val=\"{half}\"/></w:rPr><w:t xml:space=\"preserve\">{}</w:t></w:r></w:p>",
                        xml(&s)
                    );
                }
                Block::Picture(p) => {
                    let (w, h) = (p.r[2] - p.r[0], p.r[3] - p.r[1]);
                    let fit = (width / w).min(self.room[1] / h).min(1.0);
                    let emu = |v: f32| (v * fit * 12700.0).round().max(1.0) as u64;
                    let (x, y, n) = (emu(w), emu(h), self.media.len() + 1);
                    let _ = write!(
                        self.body,
                        "<w:p><w:pPr>{start}<w:spacing w:after=\"{after}\"/></w:pPr><w:r><w:drawing><wp:inline distT=\"0\" distB=\"0\" distL=\"0\" distR=\"0\"><wp:extent cx=\"{x}\" cy=\"{y}\"/><wp:docPr id=\"{n}\" name=\"Picture {n}\"/><a:graphic><a:graphicData uri=\"http://schemas.openxmlformats.org/drawingml/2006/picture\"><pic:pic><pic:nvPicPr><pic:cNvPr id=\"{n}\" name=\"Picture {n}\"/><pic:cNvPicPr/></pic:nvPicPr><pic:blipFill><a:blip r:embed=\"pic{n}\"/><a:stretch><a:fillRect/></a:stretch></pic:blipFill><pic:spPr><a:xfrm><a:off x=\"0\" y=\"0\"/><a:ext cx=\"{x}\" cy=\"{y}\"/></a:xfrm><a:prstGeom prst=\"rect\"><a:avLst/></a:prstGeom></pic:spPr></pic:pic></a:graphicData></a:graphic></wp:inline></w:drawing></w:r></w:p>"
                    );
                    let _ = write!(self.links, "<Relationship Id=\"pic{n}\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/image\" Target=\"media/image{n}.{}\"/>", p.ext);
                    self.media.push((format!("word/media/image{n}.{}", p.ext), p.data));
                }
                Block::Table(t) => self.table(t, width),
            }
            after_table = table;
        }
        if after_table {
            self.gap(false);
        }
    }

    fn gap(&mut self, new_page: bool) {
        let start = if new_page { "<w:pageBreakBefore/>" } else { "" };
        let _ = write!(self.body, "<w:p><w:pPr>{start}<w:spacing w:after=\"0\"/><w:rPr><w:sz w:val=\"12\"/></w:rPr></w:pPr></w:p>");
    }

    fn table(&mut self, mut t: Table, width: f32) {
        let fit = (width / t.columns.iter().sum::<f32>()).min(1.0);
        let twips = |v: f32| (v * fit * 20.0).round() as u32;
        self.body += "<w:tbl><w:tblPr>";
        let _ = write!(self.body, "<w:tblW w:w=\"{}\" w:type=\"dxa\"/><w:tblBorders>", twips(t.columns.iter().sum()));
        let kind = if t.lines { "single" } else { "nil" };
        for side in ["top", "left", "bottom", "right", "insideH", "insideV"] {
            let _ = write!(self.body, "<w:{side} w:val=\"{kind}\" w:sz=\"4\" w:space=\"0\" w:color=\"auto\"/>");
        }
        self.body += "</w:tblBorders><w:tblLayout w:type=\"fixed\"/><w:tblCellMar><w:left w:w=\"80\" w:type=\"dxa\"/><w:right w:w=\"80\" w:type=\"dxa\"/></w:tblCellMar></w:tblPr><w:tblGrid>";
        for c in &t.columns {
            let _ = write!(self.body, "<w:gridCol w:w=\"{}\"/>", twips(*c));
        }
        self.body += "</w:tblGrid>";
        for row in 0..t.rows {
            self.body += "<w:tr>";
            let mut here: Vec<&mut Cell> = t.cells.iter_mut().filter(|c| (c.at[0]..c.at[0] + c.at[2]).contains(&row)).collect();
            here.sort_by_key(|c| c.at[1]);
            for cell in here {
                let [r, c, tall, wide] = cell.at;
                let w: f32 = t.columns[c..c + wide].iter().sum();
                let _ = write!(self.body, "<w:tc><w:tcPr><w:tcW w:w=\"{}\" w:type=\"dxa\"/>", twips(w));
                if wide > 1 {
                    let _ = write!(self.body, "<w:gridSpan w:val=\"{wide}\"/>");
                }
                if tall > 1 {
                    self.body += if r == row { "<w:vMerge w:val=\"restart\"/>" } else { "<w:vMerge/>" };
                }
                self.body += "</w:tcPr>";
                if r == row && !cell.blocks.is_empty() {
                    self.blocks(std::mem::take(&mut cell.blocks), (w * fit - 8.0).max(4.0), false, 0);
                } else {
                    self.gap(false);
                }
                self.body += "</w:tc>";
            }
            self.body += "</w:tr>";
        }
        self.body += "</w:tbl>";
    }
}

/// Write the pages as a Word file, on paper the size of the first page.
pub fn docx(sheets: Vec<Sheet>) -> Vec<u8> {
    // Word accepts paper up to 22 inches.
    let size = sheets.first().map_or([595.0, 842.0], |s| s.size).map(|v| v.clamp(200.0, 1584.0));
    let room = size.map(|v| v - MARGIN * 2.0);
    let mut w = Writer { body: String::new(), media: vec![], links: String::new(), room: [room[0], room[1] - 24.0] };
    for s in sheets {
        let new_page = !w.body.is_empty();
        w.blocks(s.blocks, room[0], new_page, 120);
    }
    let [pw, ph, m] = [size[0], size[1], MARGIN].map(|v| (v * 20.0).round() as u32);
    let side = if pw > ph { " w:orient=\"landscape\"" } else { "" };
    let x = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>";
    let main = "application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml";
    let rels = "http://schemas.openxmlformats.org/package/2006/relationships";
    let office = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
    let draw = "http://schemas.openxmlformats.org/drawingml/2006";
    let mut files = vec![
        ("[Content_Types].xml".to_string(), format!("{x}<Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\"><Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/><Default Extension=\"xml\" ContentType=\"application/xml\"/><Default Extension=\"png\" ContentType=\"image/png\"/><Default Extension=\"jpeg\" ContentType=\"image/jpeg\"/><Override PartName=\"/word/document.xml\" ContentType=\"{main}\"/></Types>").into_bytes()),
        ("_rels/.rels".to_string(), format!("{x}<Relationships xmlns=\"{rels}\"><Relationship Id=\"rId1\" Type=\"{office}/officeDocument\" Target=\"word/document.xml\"/></Relationships>").into_bytes()),
        ("word/_rels/document.xml.rels".to_string(), format!("{x}<Relationships xmlns=\"{rels}\">{}</Relationships>", w.links).into_bytes()),
        ("word/document.xml".to_string(), format!("{x}<w:document xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\" xmlns:r=\"{office}\" xmlns:wp=\"{draw}/wordprocessingDrawing\" xmlns:a=\"{draw}/main\" xmlns:pic=\"{draw}/picture\"><w:body>{}<w:sectPr><w:pgSz w:w=\"{pw}\" w:h=\"{ph}\"{side}/><w:pgMar w:top=\"{m}\" w:right=\"{m}\" w:bottom=\"{m}\" w:left=\"{m}\" w:header=\"400\" w:footer=\"400\" w:gutter=\"0\"/></w:sectPr></w:body></w:document>", w.body).into_bytes()),
    ];
    files.extend(w.media);
    zip(&files)
}
