//! Writes pages as a Word file: styles, lists, tables, columns, headers and links.
use crate::convert::{xml, zip};
use crate::fonts::{Fonts, Pick};
use crate::layout::{Align, Around, Columns, Item, PAGE, Para, Part, Seg, flow};
use crate::word::{Block, Book, Box4, Picture, Raw, Style, Table, blocks, inside, join, mid};
use std::collections::HashMap;
use std::fmt::Write;

/// How much of a line lies above the feet of its letters, in Word.
const ABOVE: f32 = 0.8;

/// Paper, margins (left, top, right, bottom) and columns (width and the space after it).
#[derive(Clone, PartialEq)]
struct Setup {
    size: [f32; 2],
    edge: Box4,
    columns: Vec<[f32; 2]>,
    /// The text keeps its place at the top and bottom, even next to a header there.
    fixed: [bool; 2],
}

#[derive(Default)]
struct Writer {
    book: Book,
    fonts: HashMap<Option<usize>, Pick>,
    /// The size of running text, and those of headings, largest first.
    body: u32,
    heads: Vec<u32>,
    out: String,
    media: Vec<(String, Vec<u8>)>,
    /// Addresses and pictures, for the part being written.
    rels: String,
    bullets: Vec<char>,
    links: usize,
    /// Where the next thing would start on the page.
    y: f32,
    breaks: Option<&'static str>,
    /// Whether this is the start of a page or a column.
    fresh: bool,
}

fn twips(v: f32) -> i32 {
    (v * 20.0).round() as i32
}

fn hex(c: [u8; 3]) -> String {
    format!("{:02X}{:02X}{:02X}", c[0], c[1], c[2])
}

impl Writer {
    fn look(&self, n: usize) -> String {
        let s: &Style = &self.book.styles[n];
        let f = &self.fonts[&s.face];
        let name = xml(&f.name);
        let mut o = format!("<w:rFonts w:ascii=\"{name}\" w:hAnsi=\"{name}\" w:eastAsia=\"{name}\" w:cs=\"{name}\"/>");
        // The face knows its own weight. An outline can add to it.
        let own = s.face.and_then(|i| self.book.faces.get(i));
        if f.bold || (s.bold && !own.is_some_and(|o| o.bold)) {
            o += "<w:b/><w:bCs/>";
        }
        if s.italic {
            o += "<w:i/><w:iCs/>";
        }
        if own.is_some_and(|o| o.caps) {
            o += "<w:smallCaps/>";
        }
        if s.strike {
            o += "<w:strike/>";
        }
        if s.color != [0; 3] {
            let _ = write!(o, "<w:color w:val=\"{}\"/>", hex(s.color));
        }
        if f.scale != 100 {
            let _ = write!(o, "<w:w w:val=\"{}\"/>", f.scale);
        }
        let _ = write!(o, "<w:sz w:val=\"{0}\"/><w:szCs w:val=\"{0}\"/>", s.half);
        if s.under {
            o += "<w:u w:val=\"single\"/>";
        }
        match s.raise {
            1 => o += "<w:vertAlign w:val=\"superscript\"/>",
            -1 => o += "<w:vertAlign w:val=\"subscript\"/>",
            _ => {}
        }
        o
    }

    /// The mark that starts a page or a column, if one is due. Goes in front of the first text.
    fn page_break(&mut self) -> &'static str {
        if self.breaks == Some("page") {
            self.breaks = None;
            "<w:pageBreakBefore/>"
        } else {
            ""
        }
    }

    fn column_break(&mut self) -> &'static str {
        if self.breaks == Some("column") {
            self.breaks = None;
            "<w:r><w:br w:type=\"column\"/></w:r>"
        } else {
            ""
        }
    }

    /// An empty line of this height.
    fn gap(&mut self, height: f32) {
        let start = self.page_break();
        let column = self.column_break();
        let h = twips(height).clamp(20, 31000);
        self.fresh = false;
        let _ = write!(self.out, "<w:p><w:pPr>{start}<w:spacing w:before=\"0\" w:after=\"0\" w:line=\"{h}\" w:lineRule=\"exact\"/><w:rPr><w:sz w:val=\"2\"/></w:rPr></w:pPr>{column}</w:p>");
        self.y += h as f32 / 20.0;
    }

    fn runs(&mut self, p: &Para) {
        for (look, s) in &p.runs {
            let props = self.look(*look);
            let link = self.book.styles[*look].link;
            if let Some(l) = link {
                self.links += 1;
                let n = self.links;
                let _ = write!(self.rels, "<Relationship Id=\"link{n}\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink\" Target=\"{}\" TargetMode=\"External\"/>", xml(&self.book.links[l]).replace('"', "%22"));
                let _ = write!(self.out, "<w:hyperlink r:id=\"link{n}\">");
            }
            let mut text = String::new();
            let mut parts = String::new();
            let put = |text: &mut String, parts: &mut String| {
                if !text.is_empty() {
                    let _ = write!(parts, "<w:t xml:space=\"preserve\">{}</w:t>", xml(text));
                    text.clear();
                }
            };
            for c in s.chars() {
                let special = match c {
                    '\t' => "<w:tab/>",
                    '\u{AD}' => "<w:softHyphen/>",
                    PAGE => "<w:fldChar w:fldCharType=\"begin\"/></w:r><w:r>PROPS<w:instrText xml:space=\"preserve\"> PAGE </w:instrText></w:r><w:r>PROPS<w:fldChar w:fldCharType=\"separate\"/></w:r><w:r>PROPS<w:t>1</w:t></w:r><w:r>PROPS<w:fldChar w:fldCharType=\"end\"/></w:r><w:r>PROPS",
                    c => {
                        text.push(c);
                        continue;
                    }
                };
                put(&mut text, &mut parts);
                parts += &special.replace("PROPS", &format!("<w:rPr>{props}</w:rPr>"));
            }
            put(&mut text, &mut parts);
            let _ = write!(self.out, "<w:r><w:rPr>{props}</w:rPr>{parts}</w:r>");
            if link.is_some() {
                self.out += "</w:hyperlink>";
            }
        }
    }

    /// The space above something that starts at `top`. Word drops it at the start of a page, so it gets a line of its own there.
    fn before(&mut self, top: f32) -> f32 {
        if std::mem::take(&mut self.fresh) && top - self.y > 1.5 {
            self.gap(top - self.y);
        }
        (top - self.y).max(0.0)
    }

    /// A paragraph between the sides `room`.
    fn para(&mut self, p: &Para, room: [f32; 2], floats: String) {
        let before = self.before(p.base - p.pitch * ABOVE);
        self.y += before + p.pitch * p.lines as f32;
        let mut o = String::from("<w:p><w:pPr>");
        o += self.page_break();
        if let Some(b) = p.bullet {
            let n = self.bullets.iter().position(|x| *x == b).unwrap_or_else(|| {
                self.bullets.push(b);
                self.bullets.len() - 1
            });
            let _ = write!(o, "<w:numPr><w:ilvl w:val=\"0\"/><w:numId w:val=\"{}\"/></w:numPr>", n + 1);
        }
        if let Some(c) = p.shade {
            let _ = write!(o, "<w:shd w:val=\"clear\" w:color=\"auto\" w:fill=\"{}\"/>", hex(c));
        }
        let stops: Vec<_> = p.stops.iter().filter(|s| s.right || s.x > p.left + 1.0).collect();
        if !stops.is_empty() {
            o += "<w:tabs>";
            for s in stops {
                let (kind, dots) = (if s.right { "right" } else { "left" }, if s.dots { " w:leader=\"dot\"" } else { "" });
                let _ = write!(o, "<w:tab w:val=\"{kind}\"{dots} w:pos=\"{}\"/>", twips(s.x - room[0]));
            }
            o += "</w:tabs>";
        }
        let _ = write!(o, "<w:spacing w:before=\"{}\" w:after=\"0\" w:line=\"{}\" w:lineRule=\"exact\"/>", twips(before), twips(p.pitch).max(20));
        let (left, first) = (twips(p.left - room[0]), twips(p.first - p.left));
        // A little more room than the lines had, so that they do not wrap in a wider font.
        let wide = p.r[2] - p.r[0];
        let spare = wide * 0.25 + 3.0;
        let right = twips(match p.align {
            Align::Both => room[1] - p.right - 0.4,
            Align::Left if p.lines == 1 => (room[1] - p.r[2] - spare).min(0.0),
            _ => room[1] - p.right - 1.5 - wide * 0.006,
        });
        let first = match first {
            f if f < 0 => format!(" w:hanging=\"{}\"", -f),
            f => format!(" w:firstLine=\"{f}\""),
        };
        let (align, ind) = match p.align {
            Align::Left => ("", format!("<w:ind w:left=\"{left}\" w:right=\"{right}\"{first}/>")),
            Align::Both => ("<w:jc w:val=\"both\"/>", format!("<w:ind w:left=\"{left}\" w:right=\"{right}\"{first}/>")),
            Align::Right => ("<w:jc w:val=\"right\"/>", format!("<w:ind w:left=\"{}\" w:right=\"{right}\"/>", twips((p.r[0] - spare - room[0]).min(0.0)))),
            Align::Center => {
                // Keep the middle where it was, whatever the room on both sides.
                let off = (p.r[0] + p.r[2]) - (room[0] + room[1]);
                let off = if off.abs() < 3.0 { 0.0 } else { off };
                let short = ((spare - (room[1] - room[0] - off.abs() - wide)) / 2.0).max(0.0);
                let (l, r) = (twips(off.max(0.0) - short), twips((-off).max(0.0) - short));
                ("<w:jc w:val=\"center\"/>", if l == 0 && r == 0 { String::new() } else { format!("<w:ind w:left=\"{l}\" w:right=\"{r}\"/>") })
            }
        };
        let _ = write!(o, "{ind}{align}");
        let half = (p.size * 2.0).round() as u32;
        if let Some(l) = self.heads.iter().position(|h| *h == half).filter(|_| p.lines <= 3 && p.runs.iter().map(|r| r.1.len()).sum::<usize>() < 240) {
            let _ = write!(o, "<w:outlineLvl w:val=\"{}\"/>", l.min(8));
        }
        let mark = self.look(p.runs.first().map_or(0, |r| r.0));
        let _ = write!(o, "<w:rPr>{mark}</w:rPr></w:pPr>{}{floats}", self.column_break());
        self.out += &o;
        self.runs(p);
        self.out += "</w:p>";
    }

    fn drawing(&mut self, p: &mut Picture, room: [f32; 2], fixed: Option<bool>) -> String {
        let (w, h) = (p.r[2] - p.r[0], p.r[3] - p.r[1]);
        let fit = if fixed.is_some() { 1.0 } else { (room[0] / w).min(room[1] / h).min(1.0) };
        let emu = |v: f32| (v * 12700.0).round() as i64;
        let (x, y, n) = (emu(w * fit).max(1), emu(h * fit).max(1), self.media.len() + 1);
        let _ = write!(self.rels, "<Relationship Id=\"pic{n}\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/image\" Target=\"media/image{n}.{}\"/>", p.ext);
        self.media.push((format!("word/media/image{n}.{}", p.ext), std::mem::take(&mut p.data)));
        let (open, close) = match fixed {
            None => ("<wp:inline distT=\"0\" distB=\"0\" distL=\"0\" distR=\"0\">".to_string(), "</wp:inline>"),
            Some(behind) => (
                format!(
                    "<wp:anchor distT=\"0\" distB=\"0\" distL=\"0\" distR=\"0\" simplePos=\"0\" relativeHeight=\"{n}\" behindDoc=\"{}\" locked=\"0\" layoutInCell=\"1\" allowOverlap=\"1\"><wp:simplePos x=\"0\" y=\"0\"/><wp:positionH relativeFrom=\"page\"><wp:posOffset>{}</wp:posOffset></wp:positionH><wp:positionV relativeFrom=\"page\"><wp:posOffset>{}</wp:posOffset></wp:positionV>",
                    behind as u8,
                    emu(p.r[0]),
                    emu(p.r[1])
                ),
                "</wp:anchor>",
            ),
        };
        let wrap = if fixed.is_some() { "<wp:wrapNone/>" } else { "" };
        format!(
            "<w:r><w:drawing>{open}<wp:extent cx=\"{x}\" cy=\"{y}\"/>{wrap}<wp:docPr id=\"{n}\" name=\"Picture {n}\"/><a:graphic><a:graphicData uri=\"http://schemas.openxmlformats.org/drawingml/2006/picture\"><pic:pic><pic:nvPicPr><pic:cNvPr id=\"{n}\" name=\"Picture {n}\"/><pic:cNvPicPr/></pic:nvPicPr><pic:blipFill><a:blip r:embed=\"pic{n}\"/><a:stretch><a:fillRect/></a:stretch></pic:blipFill><pic:spPr><a:xfrm><a:off x=\"0\" y=\"0\"/><a:ext cx=\"{x}\" cy=\"{y}\"/></a:xfrm><a:prstGeom prst=\"rect\"><a:avLst/></a:prstGeom></pic:spPr></pic:pic></a:graphicData></a:graphic>{close}</w:drawing></w:r>"
        )
    }

    /// Things one below the other, between the sides `room`. The page or cell ends at `low`.
    fn blocks(&mut self, v: Vec<Block>, room: [f32; 2], low: f32, mut floats: String) {
        let mut last = false;
        for b in v {
            let table = matches!(b, Block::Table(_) | Block::Columns(_));
            match b {
                Block::Text(p) => self.para(&p, room, std::mem::take(&mut floats)),
                Block::Picture(mut p) => {
                    let before = self.before(p.r[1]);
                    let start = self.page_break();
                    let (wide, high) = (p.r[2] - p.r[0], p.r[3] - p.r[1]);
                    let left = twips((p.r[0] - room[0]).min(room[1] - room[0] - wide).max(-room[0]));
                    let picture = self.drawing(&mut p, [(room[1] - room[0]).max(wide.min(room[1])), (low - 10.0).max(20.0)], None);
                    let column = self.column_break();
                    let _ = write!(self.out, "<w:p><w:pPr>{start}<w:spacing w:before=\"{}\" w:after=\"0\"/><w:ind w:left=\"{left}\"/><w:rPr><w:sz w:val=\"2\"/></w:rPr></w:pPr>{column}{}{picture}</w:p>", twips(before), std::mem::take(&mut floats));
                    self.y += before + high + 0.5;
                }
                Block::Rule(r, c) => {
                    let before = self.before(mid(&r)[1] - 1.0);
                    let start = self.page_break();
                    let (left, right) = (twips(r[0] - room[0]), twips(room[1] - r[2]));
                    let thick = ((r[3] - r[1]) * 8.0).round().clamp(4.0, 48.0);
                    let column = self.column_break();
                    let _ = write!(self.out, "<w:p><w:pPr>{start}<w:pBdr><w:bottom w:val=\"single\" w:sz=\"{thick}\" w:space=\"0\" w:color=\"{}\"/></w:pBdr><w:spacing w:before=\"{}\" w:after=\"0\" w:line=\"20\" w:lineRule=\"exact\"/><w:ind w:left=\"{left}\" w:right=\"{right}\"/><w:rPr><w:sz w:val=\"2\"/></w:rPr></w:pPr>{column}{}</w:p>", hex(c), twips(before), std::mem::take(&mut floats));
                    self.y += before + 1.0;
                }
                Block::Table(t) => {
                    // Word joins tables that have nothing between them.
                    if t.r[1] - self.y >= 1.0 || last || self.breaks.is_some() {
                        self.gap((t.r[1] - self.y).max(1.0));
                    }
                    self.table(t, room);
                }
                Block::Columns(c) => {
                    let top = c.parts.iter().fold(c.r[1], |y, p| y.min(p.r[1]));
                    if top - self.y >= 1.0 || last || self.breaks.is_some() {
                        self.gap((top - self.y).max(1.0));
                    }
                    self.beside(c, room, top, low);
                }
            }
            last = table;
        }
        if !floats.is_empty() {
            let start = self.page_break();
            let _ = write!(self.out, "<w:p><w:pPr>{start}</w:pPr>{floats}</w:p>");
            last = false;
        }
        if last {
            self.gap(1.0);
        }
    }

    fn table_start(&mut self, left: f32, columns: &[f32], line: Option<[u8; 3]>) {
        let _ = write!(self.out, "<w:tbl><w:tblPr><w:tblW w:w=\"{}\" w:type=\"dxa\"/><w:tblInd w:w=\"{}\" w:type=\"dxa\"/>", twips(columns.iter().sum()), twips(left));
        if let Some(c) = line {
            self.out += "<w:tblBorders>";
            for side in ["top", "left", "bottom", "right", "insideH", "insideV"] {
                let _ = write!(self.out, "<w:{side} w:val=\"single\" w:sz=\"4\" w:space=\"0\" w:color=\"{}\"/>", hex(c));
            }
            self.out += "</w:tblBorders>";
        }
        self.out += "<w:tblLayout w:type=\"fixed\"/><w:tblCellMar><w:left w:w=\"0\" w:type=\"dxa\"/><w:right w:w=\"0\" w:type=\"dxa\"/></w:tblCellMar></w:tblPr><w:tblGrid>";
        for c in columns {
            let _ = write!(self.out, "<w:gridCol w:w=\"{}\"/>", twips(*c));
        }
        self.out += "</w:tblGrid>";
    }

    fn table(&mut self, mut t: Table, room: [f32; 2]) {
        let mut bottom = self.y;
        let line = if t.lines.is_some() { 0.5 } else { 0.0 };
        self.table_start(t.r[0] - room[0], &t.columns, t.lines);
        for (row, high) in t.rows.iter().enumerate() {
            let _ = write!(self.out, "<w:tr><w:trPr><w:trHeight w:val=\"{}\" w:hRule=\"atLeast\"/></w:trPr>", twips(*high));
            let mut here: Vec<_> = t.cells.iter_mut().filter(|c| (c.at[0]..c.at[0] + c.at[2]).contains(&row)).collect();
            here.sort_by_key(|c| c.at[1]);
            let mut real = *high;
            for cell in here {
                let [r, c, tall, wide] = cell.at;
                let _ = write!(self.out, "<w:tc><w:tcPr><w:tcW w:w=\"{}\" w:type=\"dxa\"/>", twips(t.columns[c..c + wide].iter().sum()));
                if wide > 1 {
                    let _ = write!(self.out, "<w:gridSpan w:val=\"{wide}\"/>");
                }
                if tall > 1 {
                    self.out += if r == row { "<w:vMerge w:val=\"restart\"/>" } else { "<w:vMerge/>" };
                }
                if let Some(c) = cell.fill {
                    let _ = write!(self.out, "<w:shd w:val=\"clear\" w:color=\"auto\" w:fill=\"{}\"/>", hex(c));
                }
                self.out += "</w:tcPr>";
                if r == row && !cell.blocks.is_empty() {
                    self.y = cell.r[1];
                    // A single line must not make its row higher than it was.
                    for b in &mut cell.blocks {
                        if let Block::Text(p) = b
                            && p.lines == 1
                        {
                            p.pitch = p.pitch.min((cell.r[3] - cell.r[1]).max(p.size * 0.95));
                        }
                    }
                    self.blocks(std::mem::take(&mut cell.blocks), [cell.r[0], cell.r[2]], cell.r[3], String::new());
                    if tall == 1 {
                        real = real.max(self.y - cell.r[1]);
                    }
                } else {
                    self.gap(1.0);
                }
                self.out += "</w:tc>";
            }
            self.out += "</w:tr>";
            bottom += real + line;
        }
        self.out += "</w:tbl>";
        self.y = bottom;
    }

    /// Text side by side, as a table without lines.
    fn beside(&mut self, c: Columns, room: [f32; 2], top: f32, low: f32) {
        // Cells touch each other in the middle of the gap, or at the side of a box.
        let n = c.parts.len();
        let mut xs = vec![c.parts[0].r[0]];
        for w in c.parts.windows(2) {
            xs.push(if w[0].fill.is_some() { w[0].r[2] } else if w[1].fill.is_some() { w[1].r[0] } else { (w[0].r[2] + w[1].r[0]) / 2.0 });
        }
        xs.push(c.parts[n - 1].r[2] + if c.parts[n - 1].fill.is_some() { 0.0 } else { 3.0 });
        let bottom = c.parts.iter().fold(top, |y, p| y.max(p.r[3])).min(low - 2.0).max(top + 1.0);
        self.table_start(xs[0] - room[0], &xs.windows(2).map(|w| w[1] - w[0]).collect::<Vec<_>>(), None);
        let _ = write!(self.out, "<w:tr><w:trPr><w:trHeight w:val=\"{}\" w:hRule=\"atLeast\"/></w:trPr>", twips(bottom - top));
        let mut end = bottom;
        for (i, p) in c.parts.into_iter().enumerate() {
            let _ = write!(self.out, "<w:tc><w:tcPr><w:tcW w:w=\"{}\" w:type=\"dxa\"/>", twips(xs[i + 1] - xs[i]));
            if let Some(c) = p.fill {
                let _ = write!(self.out, "<w:shd w:val=\"clear\" w:color=\"auto\" w:fill=\"{}\"/>", hex(c));
            }
            self.out += "</w:tcPr>";
            self.y = top;
            if p.blocks.is_empty() {
                self.gap(1.0);
            } else {
                self.blocks(shaded(p), [xs[i], xs[i + 1]], low, String::new());
            }
            end = end.max(self.y);
            self.out += "</w:tc>";
        }
        self.out += "</w:tr></w:tbl>";
        self.y = end;
    }

    /// End a section. The headers and numbers of a part are filled in later.
    fn section(&mut self, s: &Setup, kind: &str, part: Option<usize>, last: bool) {
        let [w, h] = s.size.map(twips);
        let [l, mut t, r, mut b] = s.edge.map(twips);
        if s.fixed[0] {
            t = -t;
        }
        if s.fixed[1] {
            b = -b;
        }
        let side = if w > h { " w:orient=\"landscape\"" } else { "" };
        let later = |what: &str| part.map_or(String::new(), |p| format!("\u{1}{what}{p}\u{2}"));
        let (refs, start) = (later("REFS"), later("START"));
        let mut o = format!("<w:sectPr>{refs}<w:type w:val=\"{kind}\"/><w:pgSz w:w=\"{w}\" w:h=\"{h}\"{side}/><w:pgMar w:top=\"{t}\" w:right=\"{r}\" w:bottom=\"{b}\" w:left=\"{l}\" \u{1}HEAD w:gutter=\"0\"/>{start}");
        if s.columns.len() > 1 {
            let _ = write!(o, "<w:cols w:num=\"{}\" w:equalWidth=\"0\">", s.columns.len());
            for c in &s.columns {
                let _ = write!(o, "<w:col w:w=\"{}\" w:space=\"{}\"/>", twips(c[0]), twips(c[1]));
            }
            o += "</w:cols>";
        } else {
            o += "<w:cols w:space=\"720\"/>";
        }
        o += &later("TITLE");
        o += "</w:sectPr>";
        if last {
            self.out += &o;
        } else {
            let _ = write!(self.out, "<w:p><w:pPr><w:spacing w:before=\"0\" w:after=\"0\" w:line=\"20\" w:lineRule=\"exact\"/><w:rPr><w:sz w:val=\"2\"/></w:rPr>{o}</w:pPr></w:p>");
            self.y += 1.0;
        }
    }
}

/// Inside a filled cell, the texts need no color behind them.
fn shaded(mut p: Part) -> Vec<Block> {
    for b in &mut p.blocks {
        if let Block::Text(t) = b
            && t.shade == p.fill
        {
            t.shade = None;
        }
    }
    p.blocks
}

/// What repeats at the top or bottom of the pages.
struct Running {
    /// On which pages: 0 all, 1 odd, 2 even.
    on: u8,
    segs: Vec<Seg>,
    rules: Vec<(Box4, [u8; 3])>,
    /// The number of the first page, if it is shown.
    start: Option<i64>,
    size: [f32; 2],
    /// The first page that has it.
    from: usize,
}

impl Running {
    /// The first page of the part that has it, if the pages before it are a part of their own.
    /// A title page without it is no such part.
    fn late(&self) -> Option<usize> {
        let one = if self.on == 0 { self.start.is_none_or(|n| n >= 0) } else { self.on == 4 };
        (self.from > one as usize).then_some(self.from)
    }
}

/// The lines closest to an edge of the page, as places in the list of texts.
fn edge_lines(raw: &Raw, top: bool, most: usize) -> Vec<Vec<usize>> {
    let h = raw.size[1];
    let near = |s: &Seg| if top { s.base < h * 0.14 } else { s.base > h * 0.87 };
    let mut v: Vec<usize> = (0..raw.segs.len()).filter(|i| near(&raw.segs[*i])).collect();
    v.sort_by(|a, b| raw.segs[*a].base.total_cmp(&raw.segs[*b].base));
    let mut out: Vec<Vec<usize>> = vec![];
    for i in v {
        match out.last_mut().filter(|o| (raw.segs[o[0]].base - raw.segs[i].base).abs() < 2.0) {
            Some(o) => o.push(i),
            None => out.push(vec![i]),
        }
    }
    for o in &mut out {
        o.sort_by(|a, b| raw.segs[*a].r[0].total_cmp(&raw.segs[*b].r[0]));
    }
    if !top {
        out.reverse();
    }
    out.truncate(most);
    out
}

/// The text with # for each number, and the numbers.
fn numbers(s: &str) -> (String, Vec<i64>) {
    let (mut shape, mut all, mut digits) = (String::new(), vec![], String::new());
    for c in s.chars().chain(['\0']) {
        if c.is_ascii_digit() {
            digits.push(c);
            continue;
        }
        if !digits.is_empty() {
            all.push(digits.parse().unwrap_or(-1));
            shape.push('#');
            digits.clear();
        }
        shape.push(c);
    }
    (shape, all)
}

/// Find a header (or a footer) and take it off the pages. The first page may do without.
fn running(raws: &mut [Raw], top: bool) -> Vec<Running> {
    let n = raws.len();
    let mut sizes: HashMap<u32, usize> = HashMap::new();
    for s in raws.iter().flat_map(|r| &r.segs) {
        *sizes.entry((s.size * 2.0).round() as u32).or_default() += s.text.len();
    }
    let usual = sizes.iter().max_by_key(|s| (*s.1, *s.0)).map_or(10.0, |s| *s.0 as f32 / 2.0);
    let said = |r: &Raw, l: &[usize]| l.iter().map(|i| r.segs[*i].text.iter().map(|c| c.s.as_str()).collect::<String>().trim().to_string()).collect::<Vec<_>>().join("\t");
    let mut out: Vec<Running> = vec![];
    let ways: &[(u8, usize, usize)] = if n >= 5 { &[(0, 0, 1), (1, 0, 2), (2, 1, 2)] } else { &[(0, 0, 1)] };
    for &(on, from, by) in ways {
        let pages: Vec<usize> = (from..n).step_by(by).collect();
        let mut found: Vec<Vec<(usize, Vec<usize>)>> = vec![];
        let mut start = None;
        let mut lasts = vec![];
        let model = pages[pages.len() / 2];
        for l in edge_lines(&raws[model], top, 3) {
            let (shape, _) = numbers(&said(&raws[model], &l));
            let base = raws[model].segs[l[0]].base;
            // Headings are larger than the text.
            if l.iter().any(|i| raws[model].segs[*i].size > (usual * 1.15).max(12.5)) {
                break;
            }
            let at: Vec<(usize, Vec<usize>, Vec<i64>)> = pages
                .iter()
                .filter_map(|&p| {
                    // Notes in the margin can go further than the number of the page.
                    edge_lines(&raws[p], top, 40).into_iter().find_map(|l| {
                        let (s, v) = numbers(&said(&raws[p], &l));
                        // Pages on other paper have it at the same distance from the edge.
                        let shift = if top { 0.0 } else { raws[p].size[1] - raws[model].size[1] };
                        (s == shape && (raws[p].segs[l[0]].base - shift - base).abs() < 3.0).then_some((p, l, v))
                    })
                })
                .collect();
            // The first pages, such as a table of contents, may be a part of their own.
            let missing = pages.iter().filter(|p| at.first().is_some_and(|a| **p >= a.0)).count() - at.len();
            if at.len() * 2 < pages.len() {
                break;
            }
            // A few pages may do without, such as those with a large picture.
            if missing > (pages.len() / 6).max(1) || (missing > 0 && pages.len() < 3) || at.len() < 2 {
                break;
            }
            // Each number stays the same or counts the pages.
            let counts = |k: usize| at.iter().all(|a| a.2[k] - a.0 as i64 == at[0].2[k] - at[0].0 as i64);
            let stays = |k: usize| at.iter().all(|a| a.2[k] == at[0].2[k]);
            let many = at[0].2.len();
            if !(0..many).all(|k| counts(k) || stays(k)) || (n == 2 && !(0..many).any(counts)) {
                break;
            }
            let counted = (0..many).find(|k| counts(*k)).map(|k| (at[0].2[k] - at[0].0 as i64, at[0].0, at[0].1.clone(), k));
            found.push(at.into_iter().map(|a| (a.0, a.1)).collect());
            lasts.push((base, counted));
        }
        // The text of the page starts a little apart from its header.
        while let Some((base, _)) = lasts.last() {
            let away = |s: &Seg| if top { s.base - base } else { base - s.base };
            let next = raws[model].segs.iter().map(away).filter(|d| *d > 2.0).fold(f32::MAX, f32::min);
            let ruled = raws[model].rules.iter().any(|r| (if top { mid(&r.0)[1] - base } else { base - mid(&r.0)[1] }) > 0.0 && (mid(&r.0)[1] - base).abs() < next);
            if ruled || next > usual * 1.7 {
                break;
            }
            lasts.pop();
            found.pop();
        }
        if found.is_empty() {
            continue;
        }
        let first = found[0][0].0;
        // The header is copied from that page. A line that is not on it stays in the text of its own pages.
        let mut here = vec![];
        for (f, (_, counted)) in found.iter().zip(&lasts) {
            let line = f.iter().find(|x| x.0 == first);
            here.push(line.is_some());
            if let (Some(x), Some((v, _, _, k))) = (line, counted) {
                start = Some(*v);
                mark(&mut raws[first].segs, &x.1, *k);
            }
        }
        let mut here = here.into_iter();
        found.retain(|_| here.next().unwrap_or(true));
        let segs: Vec<Seg> = found.iter().filter_map(|f| f.iter().find(|x| x.0 == first)).flat_map(|x| x.1.iter().map(|i| raws[first].segs[*i].clone())).collect();
        let zone = segs.iter().fold([f32::MAX, f32::MIN], |z, s| [z[0].min(s.r[1]), z[1].max(s.r[3])]);
        let near = |r: &Box4| if top { mid(r)[1] < zone[1] + 10.0 } else { mid(r)[1] > zone[0] - 10.0 };
        let shift = |p: usize| if top { 0.0 } else { raws[p].size[1] - raws[first].size[1] };
        let on_all = |r: &Box4| found[0].iter().all(|f| raws[f.0].rules.iter().any(|o| (mid(&o.0)[1] - shift(f.0) - mid(r)[1]).abs() < 1.5 && (o.0[0] - r[0]).abs() < 2.0));
        let rules: Vec<(Box4, [u8; 3])> = raws[first].rules.iter().filter(|r| near(&r.0) && on_all(&r.0)).copied().collect();
        let shifts: Vec<f32> = (0..n).map(shift).collect();
        for f in &found {
            for (p, l) in f {
                // Empty now, and taken out below.
                l.iter().for_each(|i| raws[*p].segs[*i].text.clear());
                raws[*p].rules.retain(|o| !rules.iter().any(|r| (mid(&o.0)[1] - shifts[*p] - mid(&r.0)[1]).abs() < 1.5));
            }
        }
        out.push(Running { on, segs, rules, start, size: raws[first].size, from: first });
        raws.iter_mut().for_each(|r| r.segs.retain(|s| !s.text.is_empty()));
        if on == 0 {
            break;
        }
    }
    // Word needs both kinds, or one for all pages.
    if out.len() == 1 && out[0].on > 0 {
        out[0].on += 2;
    }
    let from = out.iter().map(|r| r.from).min().unwrap_or(0);
    out.iter_mut().for_each(|r| r.from = from);
    out
}

/// Put the number of the page in place of the k-th number of a line.
fn mark(segs: &mut [Seg], line: &[usize], k: usize) {
    let mut seen = 0;
    for i in line {
        let mut inside = false;
        for c in &mut segs[*i].text {
            if !c.s.starts_with(|c: char| c.is_ascii_digit()) {
                inside = false;
                continue;
            }
            seen += !inside as usize;
            if seen == k + 1 {
                c.s = if inside { String::new() } else { PAGE.to_string() };
            }
            inside = true;
        }
    }
}

const MAIN: &str = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";
const OFFICE: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
const DRAW: &str = "http://schemas.openxmlformats.org/drawingml/2006";
const RELS: &str = "http://schemas.openxmlformats.org/package/2006/relationships";
const XML: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>";

/// Write the pages as a Word file.
pub fn docx(mut raws: Vec<Raw>, book: Book) -> Vec<u8> {
    let mut w = Writer { book, ..Default::default() };
    // Word accepts paper up to 22 inches.
    raws.iter_mut().for_each(|r| r.size = r.size.map(|v| v.clamp(72.0, 1584.0)));
    let (tops, feet) = (running(&mut raws, true), running(&mut raws, false));

    // All pages on the same paper get the same margins.
    let mut papers: Vec<([f32; 2], Box4)> = vec![];
    for r in &raws {
        let all = r.segs.iter().map(|s| [s.r[0], s.base - s.size * 0.96, s.r[2], s.r[3]]).chain(r.tables.iter().map(|t| t.r));
        let all: Vec<Box4> = all.chain(r.pictures.iter().map(|p| p.r)).collect();
        let Some(mut a) = all.iter().skip(1).fold(all.first().copied(), |a, b| a.map(|a| join(&a, b))) else { continue };
        // A tall box behind the text can start above it.
        for (f, _) in r.around.fills.iter().filter(|f| f.0[3] - f.0[1] > 60.0 && r.segs.iter().any(|s| inside(mid(&s.r), &f.0))) {
            (a[1], a[3]) = (a[1].min(f[1]), a[3].max(f[3]));
        }
        match papers.iter_mut().find(|p| p.0 == r.size) {
            Some(p) => p.1 = join(&p.1, &a),
            None => papers.push((r.size, a)),
        }
    }
    let area = |s: [f32; 2]| papers.iter().find(|p| p.0 == s).map_or([54.0, 54.0, s[0] - 54.0, s[1] - 54.0], |p| p.1);

    // Fonts, and the sizes of headings.
    let fonts = Fonts::new();
    let mut faces: Vec<Option<usize>> = w.book.styles.iter().map(|s| s.face).collect();
    faces.sort_unstable();
    faces.dedup();
    for f in faces {
        let letters = w.book.widths.get(&f).cloned().unwrap_or_default();
        w.fonts.insert(f, fonts.pick(f.map(|f| &w.book.faces[f]), &letters));
    }
    let mut sizes: HashMap<u32, usize> = HashMap::new();
    for s in raws.iter().flat_map(|r| &r.segs) {
        *sizes.entry((s.size * 2.0).round() as u32).or_default() += s.text.len();
    }
    w.body = sizes.iter().max_by_key(|s| (*s.1, *s.0)).map_or(22, |s| *s.0);
    // Headings are larger than the text, and there are few of them.
    let all: usize = sizes.values().sum();
    w.heads = sizes.iter().filter(|(s, n)| **s as f32 >= w.body as f32 * 1.14 && **n * 6 < all).map(|s| *s.0).collect();
    w.heads.sort_unstable_by(|a, b| b.cmp(a));
    w.heads.truncate(6);

    // Where parts with other headers or numbers begin.
    let mut parts: Vec<usize> = tops.iter().chain(&feet).filter_map(Running::late).chain([0]).collect();
    parts.sort_unstable();
    parts.dedup();
    let mut open: Option<(Setup, &str, Option<usize>)> = None;
    let mut edges: Vec<([f32; 2], Box4)> = vec![];
    for (page, mut raw) in raws.into_iter().enumerate() {
        let part = parts.iter().position(|p| *p == page);
        let a = area(raw.size);
        let [pw, ph] = raw.size;
        // Room is left at the bottom, for fonts that need a little more.
        let foot = feet.iter().flat_map(|f| f.segs.iter().map(|s| s.r[1] + ph - f.size[1])).fold(ph, f32::min);
        let low = ((ph - a[3]) * 0.4).clamp(8.0, 72.0);
        let head = tops.iter().flat_map(|f| f.segs.iter().map(|s| s.r[3]).chain(f.rules.iter().map(|r| r.0[3]))).fold(0.0, f32::max);
        let fixed = [head > 0.0 && head + 3.0 > a[1], foot < ph && a[3] >= foot];
        let low = if foot < ph && !fixed[1] { low.max(ph - foot + 1.0) } else { low };
        let edge = [a[0].max(0.0), a[1].max(4.0), (pw - a[2] - 1.0).max(0.0), low];
        let room = [edge[0], pw - edge[2]];
        if !edges.iter().any(|e| e.0 == raw.size) {
            edges.push((raw.size, edge));
        }
        let mut floats = String::new();
        for (mut p, behind) in std::mem::take(&mut raw.floats) {
            floats += &w.drawing(&mut p, room, Some(behind));
        }
        let mut zones: Vec<(Setup, Vec<Vec<Block>>, Vec<[f32; 2]>)> = vec![];
        let plain = Setup { size: raw.size, edge, columns: vec![], fixed };
        for b in blocks(&mut raw, [a[0], a[2]], &mut w.book) {
            match b {
                Block::Columns(c) if c.paper => {
                    let mut s = plain.clone();
                    let sides: Vec<[f32; 2]> = c.parts.iter().map(|p| [p.r[0], p.r[2]]).collect();
                    s.edge[0] = sides[0][0];
                    s.edge[2] = (pw - sides[sides.len() - 1][1] - 1.0).max(0.0);
                    s.columns = (0..sides.len()).map(|i| [sides[i][1] - sides[i][0] + 1.0, sides.get(i + 1).map_or(0.0, |n| n[0] - sides[i][1] - 1.0)]).collect();
                    zones.push((s, c.parts.into_iter().map(|p| p.blocks).collect(), sides));
                }
                b => match zones.last_mut().filter(|z| z.0.columns.is_empty()) {
                    Some(z) => z.1[0].push(b),
                    None => zones.push((plain.clone(), vec![vec![b]], vec![room])),
                },
            }
        }
        if zones.is_empty() {
            zones.push((plain.clone(), vec![vec![]], vec![room]));
        }
        for (i, (setup, parts, sides)) in zones.into_iter().enumerate() {
            let same = open.as_ref().is_some_and(|o| i == 0 && part.is_none() && o.0 == setup);
            if same {
                w.breaks = Some("page");
            } else {
                if let Some((s, kind, part)) = open.take() {
                    w.section(&s, kind, part, false);
                }
                open = Some((setup, if i == 0 { "nextPage" } else { "continuous" }, part.filter(|_| i == 0)));
            }
            if i == 0 {
                w.y = edge[1];
            }
            w.fresh = true;
            let (top, mut end) = (w.y, w.y);
            for (k, (v, side)) in parts.into_iter().zip(sides).enumerate() {
                if k > 0 {
                    w.y = top;
                    w.fresh = true;
                    w.breaks = Some("column");
                }
                w.blocks(v, side, ph - low, std::mem::take(&mut floats));
                end = end.max(w.y);
            }
            // What follows starts below the longest column.
            w.y = end;
            if w.breaks.is_some() {
                w.gap(1.0);
            }
            // A page that came out longer may use the room below.
            if let Some((s, ..)) = &mut open
                && ph - w.y < s.edge[3]
            {
                s.edge[3] = (ph - w.y - 2.0).max(4.0);
                s.fixed[1] |= foot < ph;
            }
        }
    }
    if let Some((s, kind, part)) = open {
        w.section(&s, kind, part, true);
    }
    finish(w, tops, feet, edges, parts)
}

/// Add headers, footers, lists and settings, and pack it all.
fn finish(mut w: Writer, tops: Vec<Running>, feet: Vec<Running>, edges: Vec<([f32; 2], Box4)>, parts: Vec<usize>) -> Vec<u8> {
    let mut body = std::mem::take(&mut w.out);
    let links = std::mem::take(&mut w.rels);
    let start = tops.iter().chain(&feet).find_map(|r| r.start);
    let untitled = |r: &Running| r.on == 0 && r.from == 1 && r.late().is_none();
    let title = tops.iter().chain(&feet).any(untitled);
    // The number on the first page of each part.
    let numbers: Vec<Option<i64>> = parts.iter().map(|p| tops.iter().chain(&feet).filter(|r| r.late().unwrap_or(0) == *p).find_map(|r| r.start).map(|n| n + *p as i64)).collect();
    let apart = tops.iter().chain(&feet).any(|r| r.on > 0);
    let mut refs = vec![String::new(); parts.len()];
    let (mut rels, mut types) = (String::new(), String::new());
    let mut files: Vec<(String, Vec<u8>)> = vec![];
    let mut away = [36.0f32, 36.0];
    let space = format!("xmlns:w=\"{MAIN}\" xmlns:r=\"{OFFICE}\" xmlns:wp=\"{DRAW}/wordprocessingDrawing\" xmlns:a=\"{DRAW}/main\" xmlns:pic=\"{DRAW}/picture\"");
    for (kind, all) in [("header", tops), ("footer", feet)] {
        for r in all {
            let Some((_, edge)) = edges.iter().find(|e| e.0 == r.size) else { continue };
            let part = parts.iter().position(|p| *p == r.late().unwrap_or(0)).unwrap_or(0);
            let room = [edge[0], r.size[0] - edge[2]];
            // Headers can be wider than the text.
            let reach = r.segs.iter().fold(room[1] - 1.0, |x, s| x.max(s.r[2]));
            let items = r.segs.into_iter().map(Item::Seg).chain(r.rules.into_iter().map(|(r, c)| Item::Rule(r, c))).collect();
            let v = flow(items, [room[0], reach], &Around::default(), &mut w.book, 0);
            let high = |b: &Block| if let Block::Text(p) = b { p.base - p.pitch * ABOVE } else { b.area()[1] };
            let from = v.first().map_or(36.0, high);
            w.y = from;
            w.blocks(v, room, r.size[1], String::new());
            if kind == "header" {
                away[0] = from.max(0.0);
            } else {
                away[1] = (r.size[1] - w.y).max(0.0);
            }
            // Odd and even pages follow the number that Word shows.
            let odd = (start.unwrap_or(1) % 2 != 0) == (r.on % 2 == 1);
            let mut uses = vec![if r.on == 0 || odd { "default" } else { "even" }];
            if r.on == 0 && title && r.from == 0 {
                uses.push("first");
            }
            let (inner, links) = (std::mem::take(&mut w.out), std::mem::take(&mut w.rels));
            for u in uses {
                let n = files.len() + 1;
                let name = format!("{kind}{n}.xml");
                let tag = if kind == "header" { "hdr" } else { "ftr" };
                let _ = write!(refs[part], "<w:{kind}Reference w:type=\"{u}\" r:id=\"head{n}\"/>");
                let _ = write!(rels, "<Relationship Id=\"head{n}\" Type=\"{OFFICE}/{kind}\" Target=\"{name}\"/>");
                let _ = write!(types, "<Override PartName=\"/word/{name}\" ContentType=\"application/vnd.openxmlformats-officedocument.wordprocessingml.{kind}+xml\"/>");
                files.push((format!("word/{name}"), format!("{XML}<w:{tag} {space}>{inner}</w:{tag}>").into_bytes()));
                files.push((format!("word/_rels/{name}.rels"), format!("{XML}<Relationships xmlns=\"{RELS}\">{links}</Relationships>").into_bytes()));
            }
        }
    }
    // Only the first section of a part holds these. The others take them over.
    for (i, (refs, number)) in refs.iter().zip(numbers).enumerate() {
        let number = number.map_or(String::new(), |n| format!("<w:pgNumType w:start=\"{}\"/>", n.max(0)));
        body = body.replacen(&format!("\u{1}REFS{i}\u{2}"), refs, 1).replacen(&format!("\u{1}START{i}\u{2}"), &number, 1);
        body = body.replacen(&format!("\u{1}TITLE{i}\u{2}"), if title && i == 0 { "<w:titlePg/>" } else { "" }, 1);
    }
    body = body.replace("\u{1}HEAD", &format!("w:header=\"{}\" w:footer=\"{}\"", twips(away[0]), twips(away[1])));

    let mut lists = String::new();
    for (i, b) in w.bullets.iter().enumerate() {
        let font = if matches!(b, '•' | '–' | '▪') { "Arial" } else { "Segoe UI Symbol" };
        let _ = write!(lists, "<w:abstractNum w:abstractNumId=\"{i}\"><w:multiLevelType w:val=\"hybridMultilevel\"/><w:lvl w:ilvl=\"0\"><w:start w:val=\"1\"/><w:numFmt w:val=\"bullet\"/><w:lvlText w:val=\"{b}\"/><w:lvlJc w:val=\"left\"/><w:pPr><w:ind w:left=\"360\" w:hanging=\"360\"/></w:pPr><w:rPr><w:rFonts w:ascii=\"{font}\" w:hAnsi=\"{font}\" w:cs=\"{font}\"/><w:b w:val=\"0\"/><w:i w:val=\"0\"/></w:rPr></w:lvl></w:abstractNum>");
    }
    for i in 0..w.bullets.len() {
        let _ = write!(lists, "<w:num w:numId=\"{}\"><w:abstractNumId w:val=\"{i}\"/></w:num>", i + 1);
    }
    let main = w.fonts.values().next().map_or("Calibri", |f| &f.name);
    let main = xml(main);
    let half = w.body;
    let word = "application/vnd.openxmlformats-officedocument.wordprocessingml";
    let part = |name: &str, kind: &str| format!("<Override PartName=\"/word/{name}.xml\" ContentType=\"{word}.{kind}+xml\"/>");
    let rel = |id: &str| format!("<Relationship Id=\"{id}\" Type=\"{OFFICE}/{id}\" Target=\"{id}.xml\"/>");
    let known = part("document", "document.main") + &part("styles", "styles") + &part("settings", "settings") + &part("numbering", "numbering");
    let mut all = vec![
        ("[Content_Types].xml".to_string(), format!("{XML}<Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\"><Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/><Default Extension=\"xml\" ContentType=\"application/xml\"/><Default Extension=\"png\" ContentType=\"image/png\"/><Default Extension=\"jpeg\" ContentType=\"image/jpeg\"/>{known}{types}</Types>").into_bytes()),
        ("_rels/.rels".to_string(), format!("{XML}<Relationships xmlns=\"{RELS}\"><Relationship Id=\"rId1\" Type=\"{OFFICE}/officeDocument\" Target=\"word/document.xml\"/></Relationships>").into_bytes()),
        ("word/_rels/document.xml.rels".to_string(), format!("{XML}<Relationships xmlns=\"{RELS}\">{}{}{}{rels}{links}</Relationships>", rel("styles"), rel("settings"), rel("numbering")).into_bytes()),
        ("word/document.xml".to_string(), format!("{XML}<w:document {space}><w:body>{body}</w:body></w:document>").into_bytes()),
        ("word/styles.xml".to_string(), format!("{XML}<w:styles xmlns:w=\"{MAIN}\"><w:docDefaults><w:rPrDefault><w:rPr><w:rFonts w:ascii=\"{main}\" w:hAnsi=\"{main}\" w:eastAsia=\"{main}\" w:cs=\"{main}\"/><w:sz w:val=\"{half}\"/><w:szCs w:val=\"{half}\"/></w:rPr></w:rPrDefault><w:pPrDefault><w:pPr><w:widowControl w:val=\"0\"/><w:spacing w:before=\"0\" w:after=\"0\"/></w:pPr></w:pPrDefault></w:docDefaults><w:style w:type=\"paragraph\" w:default=\"1\" w:styleId=\"Normal\"><w:name w:val=\"Normal\"/><w:qFormat/></w:style></w:styles>").into_bytes()),
        ("word/settings.xml".to_string(), format!("{XML}<w:settings xmlns:w=\"{MAIN}\"><w:defaultTabStop w:val=\"720\"/>{}<w:compat><w:compatSetting w:name=\"compatibilityMode\" w:uri=\"http://schemas.microsoft.com/office/word\" w:val=\"15\"/></w:compat></w:settings>", if apart { "<w:evenAndOddHeaders/>" } else { "" }).into_bytes()),
        ("word/numbering.xml".to_string(), format!("{XML}<w:numbering xmlns:w=\"{MAIN}\">{lists}</w:numbering>").into_bytes()),
    ];
    all.extend(files);
    all.extend(w.media);
    zip(&all)
}
