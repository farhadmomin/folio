use crate::tabs::Tabs;
use crate::convert::{self, To};
use crate::pick::{From, Pick, Subset};
use crate::print::{Order, Scale, Turn};
use crate::{dialogs, edit, engine, engine::Kind, ocr, print};
use eframe::egui::{self, Event};
use lopdf::{Document, Object, Stream, dictionary};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize};

/// Build a small PDF with one line of text per page.
/// Different for each run, as Windows uses process numbers again.
fn run() -> &'static str {
    static RUN: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    RUN.get_or_init(|| format!("{}-{}", std::process::id(), std::time::UNIX_EPOCH.elapsed().unwrap().as_micros()))
}

pub fn sample(lines: &[&str]) -> Vec<u8> {
    let mut d = Document::with_version("1.5");
    let root = d.new_object_id();
    let font = d.add_object(dictionary! { "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica" });
    let mut kids: Vec<Object> = vec![];
    for l in lines {
        let c = d.add_object(Stream::new(dictionary! {}, format!("BT /F1 24 Tf 72 700 Td ({l}) Tj ET").into_bytes()));
        kids.push(d.add_object(dictionary! { "Type" => "Page", "Parent" => root, "Contents" => c }).into());
    }
    // Resources and MediaBox are inherited, as in many real files.
    d.objects.insert(root, dictionary! {
        "Type" => "Pages", "Count" => kids.len() as i64, "Kids" => kids,
        "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
        "Resources" => dictionary! { "Font" => dictionary! { "F1" => font } },
    }.into());
    let cat = d.add_object(dictionary! { "Type" => "Catalog", "Pages" => root });
    d.trailer.set("Root", cat);
    edit::save(&mut d).unwrap()
}

fn chars(b: &Arc<Vec<u8>>, p: usize) -> Vec<engine::Ch> {
    engine::text_of(&engine::open(b).unwrap().pages()[p])
}

fn text(b: &[u8], p: usize) -> String {
    chars(&Arc::new(b.to_vec()), p).iter().map(|c| c.s.as_str()).collect()
}

#[test]
fn text_positions() {
    let b = Arc::new(sample(&["Hello Folio"]));
    let t = chars(&b, 0);
    assert_eq!(t.iter().map(|c| c.s.as_str()).collect::<String>().trim(), "Hello Folio");
    let r = t[0].r;
    assert!((r[0] - 72.0).abs() < 1.0 && r[1] < 92.0 && r[3] > 92.0 && r[3] - r[1] > 20.0 && r[3] - r[1] < 30.0, "{r:?}");
}

#[test]
fn page_edits() {
    let mut d = edit::load(&sample(&["one", "two", "three"])).unwrap();
    edit::move_page(&mut d, 2, 0).unwrap();
    edit::delete(&mut d, 1).unwrap();
    edit::rotate(&mut d, 0, 90).unwrap();
    assert_eq!(edit::insert(&mut d, 0, &sample(&["four", "five"])).unwrap(), 2);
    let b = edit::save(&mut d).unwrap();
    let got: Vec<_> = (0..4).map(|p| text(&b, p).trim().to_string()).collect();
    assert_eq!(got, ["three", "four", "five", "two"]);
    let info = engine::page_info(&Arc::new(b.clone())).unwrap();
    assert_eq!((info.len(), info[0].0, info[1].0), (4, [792.0, 612.0], [612.0, 792.0]));
    let x = edit::extract(&edit::load(&b).unwrap(), &[3]).unwrap();
    assert_eq!((text(&x, 0).trim(), engine::page_info(&Arc::new(x.clone())).unwrap().len()), ("two", 1));
}

/// A page that is deleted or left out leaves nothing behind in the file: not its text, and not what was filled in on it.
#[test]
fn deleted_pages_are_gone_from_the_file() {
    use lopdf::Object;
    let mut d = edit::load(&sample(&["Keep one", "SECRET words", "Keep three"])).unwrap();
    let p = edit::pages(&d);
    // A field of the form with its box on page 2, a bookmark and a link to that page, and an opening view.
    let field = d.new_object_id();
    let on_page = d.add_object(dictionary! { "Type" => "Annot", "Subtype" => "Widget", "Parent" => field, "P" => p[1], "Rect" => vec![10.into(), 10.into(), 90.into(), 30.into()] });
    let other = d.add_object(dictionary! { "Type" => "Annot", "Subtype" => "Widget", "FT" => "Tx", "T" => Object::string_literal("kept"), "V" => Object::string_literal("PUBLIC value"), "P" => p[0], "Rect" => vec![10.into(), 10.into(), 90.into(), 30.into()] });
    d.objects.insert(field, dictionary! { "FT" => "Tx", "T" => Object::string_literal("name"), "V" => Object::string_literal("HIDDEN value"), "Kids" => vec![on_page.into()] }.into());
    let form = d.add_object(dictionary! { "Fields" => vec![field.into(), other.into()] });
    let link = d.add_object(dictionary! { "Type" => "Annot", "Subtype" => "Link", "Rect" => vec![10.into(), 50.into(), 90.into(), 70.into()], "Dest" => vec![p[1].into(), "Fit".into()] });
    d.get_dictionary_mut(p[1]).unwrap().set("Annots", vec![Object::from(on_page)]);
    d.get_dictionary_mut(p[0]).unwrap().set("Annots", vec![Object::from(link), other.into()]);
    let outlines = d.new_object_id();
    let mark = d.add_object(dictionary! { "Title" => Object::string_literal("To the secret"), "Parent" => outlines, "Dest" => vec![p[1].into(), "Fit".into()] });
    d.objects.insert(outlines, dictionary! { "Type" => "Outlines", "First" => mark, "Last" => mark, "Count" => 1 }.into());
    let cat = d.catalog_mut().unwrap();
    cat.set("AcroForm", form);
    cat.set("Outlines", outlines);
    cat.set("OpenAction", vec![Object::from(p[1]), "Fit".into()]);
    let whole = Arc::new(edit::save(&mut d).unwrap());
    let holds = |b: &[u8], what: &str| {
        let d = edit::load(b).unwrap();
        d.objects.values().any(|o| match o {
            Object::Stream(s) => String::from_utf8_lossy(&s.get_plain_content().unwrap_or_else(|_| s.content.clone())).contains(what),
            o => format!("{o:?}").contains(what),
        })
    };
    assert!(holds(&whole, "SECRET") && holds(&whole, "HIDDEN value"));

    let mut d = edit::load(&whole).unwrap();
    edit::delete(&mut d, 1).unwrap();
    let cut = Arc::new(edit::save(&mut d).unwrap());
    assert!(!holds(&cut, "SECRET") && !holds(&cut, "HIDDEN value") && holds(&cut, "PUBLIC value") && cut.len() < whole.len());
    assert_eq!((0..2).map(|n| text(&cut, n).trim().to_string()).collect::<Vec<_>>(), ["Keep one", "Keep three"]);
    // The bookmark and the link lead nowhere now, and reading them does no harm.
    let nav = crate::links::read(&cut);
    assert_eq!((nav.marks.len(), nav.fields.values().map(|f| f.len()).sum::<usize>()), (1, 1));

    let one = edit::extract(&edit::load(&whole).unwrap(), &[0]).unwrap();
    assert!(!holds(&one, "SECRET") && !holds(&one, "HIDDEN value") && !holds(&one, "Keep three") && holds(&one, "Keep one"));
    assert_eq!(engine::page_info(&Arc::new(one)).unwrap().len(), 1);

    // What the page list handed down to the pages does not reach pages put in from another file.
    let mut d = edit::load(&sample(&["turned"])).unwrap();
    let root = d.catalog().unwrap().get(b"Pages").unwrap().as_reference().unwrap();
    let page = edit::pages(&d)[0];
    d.get_dictionary_mut(page).unwrap().remove(b"Rotate");
    d.get_dictionary_mut(root).unwrap().set("Rotate", Object::Real(90.0));
    edit::insert(&mut d, 0, &sample(&["upright"])).unwrap();
    edit::rotate(&mut d, 0, 90).unwrap();
    let both = engine::page_info(&Arc::new(edit::save(&mut d).unwrap())).unwrap();
    assert_eq!((both[0].0, both[1].0), ([612.0, 792.0], [612.0, 792.0]));
}

#[test]
fn marks_are_drawn_and_saved() {
    let b = Arc::new(sample(&["Hello"]));
    let tf = engine::page_info(&b).unwrap()[0].1;
    let mut d = edit::load(&b).unwrap();
    for m in [
        edit::Mark::Highlight(vec![[72.0, 70.0, 130.0, 98.0]]),
        edit::Mark::Pen(vec![[100.0, 200.0], [200.0, 260.0]], 2.0),
        edit::Mark::Rect([300.0, 300.0, 400.0, 350.0], 1.5),
        edit::Mark::Cover([10.0, 10.0, 20.0, 20.0]),
        edit::Mark::Text([100.0, 400.0], "Typed (note)".into(), 14.0),
    ] {
        edit::mark(&mut d, 0, tf, &m, [1.0, 0.8, 0.2]).unwrap();
    }
    let out = edit::save(&mut d).unwrap();
    let page = edit::pages(&d)[0];
    assert_eq!(d.get_dictionary(page).unwrap().get(b"Annots").unwrap().as_array().unwrap().len(), 5);
    assert!(text(&out, 0).contains("Typed (note)"));
    if let Ok(p) = std::env::var("FOLIO_SAMPLE") { std::fs::write(p, out).unwrap(); }
}

/// Drives the real interface with simulated input, without opening a window.
struct Robot {
    ctx: egui::Context,
    /// The whole window. What belongs to the document in front can be used directly.
    app: Tabs,
    time: f64,
    labels: Vec<(String, egui::Pos2)>,
    /// Textures and shapes of the last frame, to draw the window as a picture.
    tex: std::collections::HashMap<egui::TextureId, ([usize; 2], Vec<egui::Color32>)>,
    shapes: Vec<egui::epaint::ClippedShape>,
    /// Size of the window, if not the usual one.
    size: Option<egui::Vec2>,
}

impl Robot {
    fn new(file: PathBuf) -> Self {
        let ctx = egui::Context::default();
        let app = Tabs::new(&ctx, vec![file]);
        let mut r = Self { ctx, app, time: 0.0, labels: vec![], tex: Default::default(), shapes: vec![], size: None };
        r.settle();
        r
    }

    fn frame(&mut self, events: Vec<Event>) {
        self.time += 0.05;
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, self.size.unwrap_or(egui::vec2(1100.0, 800.0)))),
            time: Some(self.time),
            events,
            ..Default::default()
        };
        let app = &mut self.app;
        let out = self.ctx.run_ui(input, |ui| app.draw(ui));
        for (id, part) in out.textures_delta.set.iter().flat_map(|(id, l)| l.iter().map(move |p| (id, p))) {
            let egui::ImageData::Color(new) = &part.image;
            match part.pos {
                None => _ = self.tex.insert(*id, (new.resolution(), new.pixels().to_vec())),
                Some([x, y]) => {
                    let t = self.tex.get_mut(id).unwrap();
                    let [w, h] = new.resolution();
                    for j in 0..h {
                        let to = (y + j) * t.0[0] + x;
                        t.1[to..to + w].copy_from_slice(&new.pixels()[j * w..(j + 1) * w]);
                    }
                }
            }
        }
        self.shapes = out.shapes.clone();
        self.labels = out
            .shapes
            .iter()
            .filter_map(|s| match &s.shape {
                egui::Shape::Text(t) => Some((t.galley.text().to_string(), t.visual_bounding_rect().center())),
                _ => None,
            })
            .collect();
    }

    /// Draw the window without a graphics card.
    fn picture(&mut self, name: &str) {
        // Time for previews and pages to arrive.
        for _ in 0..50 {
            self.frame(vec![]);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let (w, h) = (1100usize, 800usize);
        let mut px = vec![[0f32; 3]; w * h];
        for p in self.ctx.tessellate(self.shapes.clone(), 1.0) {
            let egui::epaint::Primitive::Mesh(m) = p.primitive else { continue };
            let Some(t) = self.tex.get(&m.texture_id) else { continue };
            let c = p.clip_rect;
            for i in m.indices.chunks(3) {
                let v = [0, 1, 2].map(|k| m.vertices[i[k] as usize]);
                let edge = |a: egui::Pos2, b: egui::Pos2, q: egui::Pos2| (b.x - a.x) * (q.y - a.y) - (b.y - a.y) * (q.x - a.x);
                let all = edge(v[0].pos, v[1].pos, v[2].pos);
                if all == 0.0 { continue; }
                let span = |f: fn(egui::Pos2) -> f32, lo: f32, hi: f32, most: usize| {
                    let (a, b) = (v.iter().map(|v| f(v.pos)).fold(f32::MAX, f32::min).max(lo), v.iter().map(|v| f(v.pos)).fold(f32::MIN, f32::max).min(hi));
                    (a - 0.5).ceil().max(0.0) as usize..((b - 0.5).ceil().max(0.0) as usize).min(most)
                };
                for y in span(|p| p.y, c.top(), c.bottom(), h) {
                    for x in span(|p| p.x, c.left(), c.right(), w) {
                        let q = egui::pos2(x as f32 + 0.5, y as f32 + 0.5);
                        let k = [edge(v[1].pos, v[2].pos, q) / all, edge(v[2].pos, v[0].pos, q) / all, edge(v[0].pos, v[1].pos, q) / all];
                        if k.iter().any(|k| *k < 0.0) { continue; }
                        let mix = |f: &dyn Fn(usize) -> f32| (0..3).map(|i| f(i) * k[i]).sum::<f32>();
                        let (tx, ty) = (mix(&|i| v[i].uv.x) * t.0[0] as f32 - 0.5, mix(&|i| v[i].uv.y) * t.0[1] as f32 - 0.5);
                        let near = |u: f32, n: usize| (u.round().max(0.0) as usize).min(n - 1);
                        let a = t.1[near(ty, t.0[1]) * t.0[0] + near(tx, t.0[0])].to_array();
                        let col = |n: usize| mix(&|i| v[i].color.to_array()[n] as f32) * a[n] as f32 / 65025.0;
                        let under = 1.0 - col(3);
                        let o = &mut px[y * w + x];
                        for n in 0..3 { o[n] = col(n) + o[n] * under; }
                    }
                }
            }
        }
        let raw = px.iter().flat_map(|p| p.map(|v| (v * 255.0).round().clamp(0.0, 255.0) as u8)).collect();
        image::RgbImage::from_raw(w as u32, h as u32, raw).unwrap().save(std::env::var("FOLIO_SAMPLE").unwrap() + "-" + name + ".png").unwrap();
    }

    /// Run frames until the text of page 1 has arrived.
    fn settle(&mut self) {
        for _ in 0..200 {
            self.frame(vec![]);
            if self.app.text.contains_key(&0) && self.app.tex.contains_key(&(0, Kind::Page)) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("page 1 never loaded: {}", self.app.msg);
    }

    /// Screen position of a point on page 1, given in page points.
    fn at(&self, x: f32, y: f32) -> egui::Pos2 {
        self.app.spot(0, self.noted("page 1").unwrap().min, self.app.zoom).pos([x, y])
    }

    /// Where something without text was drawn.
    fn noted(&self, name: &str) -> Option<egui::Rect> {
        self.ctx.data(|d| d.get_temp::<std::collections::HashMap<String, egui::Rect>>(egui::Id::NULL)).unwrap_or_default().get(name).copied()
    }

    /// Click an icon by its name.
    fn icon(&mut self, name: &str) {
        for _ in 0..10 { self.frame(vec![]); }
        let r = self.noted(name).unwrap_or_else(|| panic!("no icon {name}"));
        self.click(r.center());
    }

    fn button(&mut self, pos: egui::Pos2, pressed: bool) {
        let button = egui::PointerButton::Primary;
        self.frame(vec![Event::PointerMoved(pos), Event::PointerButton { pos, button, pressed, modifiers: Default::default() }]);
    }

    fn drag(&mut self, a: egui::Pos2, b: egui::Pos2) {
        self.frame(vec![Event::PointerMoved(a)]);
        self.button(a, true);
        for i in 1..=8 {
            self.frame(vec![Event::PointerMoved(a + (b - a) * (i as f32 / 8.0))]);
        }
        self.button(b, false);
        self.settle();
    }

    fn click(&mut self, p: egui::Pos2) {
        self.frame(vec![Event::PointerMoved(p)]);
        self.button(p, true);
        self.button(p, false);
        self.frame(vec![]);
    }

    /// Click the last drawn copy of a label, which is the one on top.
    fn press(&mut self, label: &str) {
        for _ in 0..10 { self.frame(vec![]); }
        let at = self.labels.iter().rev().find(|l| l.0 == label).unwrap_or_else(|| panic!("no {label}: {:?}", self.labels)).1;
        self.click(at);
    }

    fn key(&mut self, key: egui::Key, modifiers: egui::Modifiers) {
        for pressed in [true, false] {
            self.frame(vec![Event::Key { key, physical_key: None, pressed, repeat: false, modifiers }]);
        }
    }

    fn annots(&self) -> usize {
        let d = edit::load(self.app.bytes.as_ref().unwrap()).unwrap();
        let n = d.get_dictionary(edit::pages(&d)[0]).unwrap().get(b"Annots").map_or(0, |a| a.as_array().unwrap().len());
        n
    }
}

fn file(name: &str, lines: &[&str]) -> PathBuf {
    let p = std::env::temp_dir().join(format!("folio-test-{}-{name}.pdf", run()));
    std::fs::write(&p, sample(lines)).unwrap();
    p
}

#[test]
fn select_highlight_undo_save() {
    let f = file("tools", &["Hello Folio", "second page"]);
    let mut r = Robot::new(f.clone());
    let (a, b) = (r.at(73.0, 86.0), r.at(124.0, 86.0));
    r.drag(a, b);
    assert_eq!(r.app.copied().as_deref(), Some("Hello"));
    assert_eq!(r.annots(), 0);
    r.key(egui::Key::H, Default::default());
    r.drag(a, b);
    assert_eq!(r.annots(), 1);
    r.key(egui::Key::P, Default::default());
    r.drag(r.at(100.0, 200.0), r.at(200.0, 250.0));
    assert_eq!((r.annots(), r.app.dirty), (2, true));
    r.key(egui::Key::Z, egui::Modifiers::COMMAND);
    r.settle();
    assert_eq!(r.annots(), 1);
    r.key(egui::Key::Y, egui::Modifiers::COMMAND);
    r.settle();
    assert_eq!(r.annots(), 2);
    r.key(egui::Key::S, egui::Modifiers::COMMAND);
    assert!(!r.app.dirty, "{}", r.app.msg);
    let saved = Robot::new(f.clone());
    assert_eq!(saved.annots(), 2);
    std::fs::remove_file(f).unwrap();
}

#[test]
fn type_text_and_find() {
    let f = file("text", &["Hello Folio", "second page has folio too"]);
    let mut r = Robot::new(f.clone());
    r.key(egui::Key::T, Default::default());
    r.click(r.at(100.0, 300.0));
    // Letters that are also shortcuts must go into the text.
    r.frame(vec![Event::Text("What a hope".into())]);
    r.click(r.at(300.0, 420.0));
    r.settle();
    assert_eq!(r.annots(), 1);
    let t: String = r.app.text[&0].iter().map(|c| c.s.as_str()).collect();
    assert!(t.contains("What a hope"), "{t}");
    r.key(egui::Key::F, egui::Modifiers::COMMAND);
    r.frame(vec![]);
    r.frame(vec![Event::Text("folio".into())]);
    for _ in 0..100 {
        r.frame(vec![]);
        if r.app.text.len() == 2 { break; }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(r.app.hits.iter().map(|h| h.0).collect::<Vec<_>>(), [0, 1]);
    r.key(egui::Key::Enter, Default::default());
    for _ in 0..30 { r.frame(vec![]); }
    assert_eq!((r.app.hit, r.app.cur), (1, 1));
    std::fs::remove_file(f).unwrap();
}

/// Word ends its lines with a space, and TeX sets a comma in another font than the word before it.
#[test]
fn adding_to_the_end_of_a_line() {
    let lines = |b: &Arc<Vec<u8>>| editable(b, 0).into_iter().map(|l| l.0).collect::<Vec<_>>();
    let b = page_of("BT /F1 12 Tf 72 700 Td (North Trading ) Tj ET BT /F1 12 Tf 72 650 Td (Other line) Tj ET");
    let (b, _) = retype(&b, 0, "North Trading", "North Trading Ltd").unwrap();
    assert_eq!(lines(&b), ["North Trading Ltd", "Other line"]);
    // The line can be changed again as a whole.
    let (b, _) = retype(&b, 0, "North Trading Ltd", "North Trading").unwrap();
    assert_eq!(lines(&b), ["North Trading", "Other line"]);
    // The comma keeps its font, and the new letter looks like it.
    let b = pages_of(&["BT /F4 10 Tf 72 700 Td (code) Tj /F3 10 Tf (,) Tj ET".to_string()]);
    let (b, lost) = retype(&b, 0, "code,", "code,e").unwrap();
    let e = chars(&b, 0).into_iter().rfind(|c| c.s == "e").unwrap();
    assert!(lines(&b) == ["code,e"] && lost == 0 && (e.r[0] - 98.5).abs() < 0.5, "{:?} {:?}", lines(&b), e.r);
}

/// Text marked on one page must not be looked up among the letters of another, which may have none.
#[test]
fn highlighting_a_page_without_text() {
    use egui::{Key, Modifiers};
    let f = file("blank", &["Some words to select here", ""]);
    let mut r = Robot::new(f.clone());
    r.settle();
    r.drag(r.at(75.0, 105.0), r.at(250.0, 105.0));
    assert!(r.app.sel.is_some());
    r.key(Key::End, Modifiers::NONE);
    for _ in 0..40 { r.frame(vec![]); std::thread::sleep(std::time::Duration::from_millis(5)); }
    assert_eq!(r.app.cur, 1);
    let page = r.noted("page 2").unwrap();
    for tool in [Key::H, Key::U] {
        r.key(tool, Modifiers::NONE);
        r.drag(page.min + egui::vec2(60.0, 60.0), page.min + egui::vec2(200.0, 90.0));
    }
    assert!(r.app.msg.contains("no text here"), "{}", r.app.msg);
    std::fs::remove_file(f).unwrap();
}

/// Zooming and opening a panel keep the place in the document, and Page Down does not skip half a page.
#[test]
fn zooming_keeps_the_place() {
    use egui::{Key, Modifiers};
    let lines = vec!["A page"; 30];
    let f = file("place", &lines);
    let mut r = Robot::new(f.clone());
    let rest = |r: &mut Robot| for _ in 0..30 { r.frame(vec![]); };
    r.settle();
    (r.app.goto, r.app.goto_y) = (Some(20), 300.0);
    rest(&mut r);
    assert!(r.app.cur == 20 && (r.app.top - 300.0).abs() < 3.0, "{} {}", r.app.cur, r.app.top);
    r.icon("Pages");
    rest(&mut r);
    assert!(r.app.cur == 20 && (r.app.top - 300.0).abs() < 3.0, "{} {}", r.app.cur, r.app.top);
    r.key(Key::Plus, Modifiers::COMMAND);
    rest(&mut r);
    r.key(Key::Minus, Modifiers::COMMAND);
    rest(&mut r);
    assert!(r.app.cur == 20 && (r.app.top - 300.0).abs() < 3.0, "{} {}", r.app.cur, r.app.top);
    // The page is higher than the window, so Page Down moves by nearly a window and skips nothing.
    let seen = r.app.view;
    r.key(Key::PageDown, Modifiers::NONE);
    rest(&mut r);
    let next = 300.0 + seen * 0.9 - 792.0 - 14.0 / r.app.zoom;
    assert!(seen < 792.0 && r.app.cur == 21 && (r.app.top - next).abs() < 3.0, "{} {} {seen}", r.app.cur, r.app.top);
    r.key(Key::Space, Modifiers::SHIFT);
    rest(&mut r);
    assert!((r.app.top - 300.0).abs() < 3.0, "{}", r.app.top);
    // A page that fits is turned as a whole.
    r.app.fit_to(true);
    rest(&mut r);
    let at = r.app.cur;
    r.key(Key::PageDown, Modifiers::NONE);
    rest(&mut r);
    assert_eq!(r.app.cur, at + 1);
    std::fs::remove_file(f).unwrap();
}

/// The number of the page is shown in full in long documents too.
#[test]
fn long_page_numbers_fit() {
    let lines = vec!["x"; 1005];
    let f = file("long", &lines);
    let mut r = Robot::new(f.clone());
    for page in [103, 1004] {
        r.app.goto = Some(page - 1);
        for _ in 0..30 { r.frame(vec![]); }
        assert!(r.app.cur == page - 1 && r.labels.iter().any(|l| l.0 == page.to_string()), "{page}: {:?}", r.labels.iter().map(|l| &l.0).filter(|l| l.len() < 6).collect::<Vec<_>>());
    }
    std::fs::remove_file(f).unwrap();
}

/// Ctrl+F gives the keyboard to the find box each time, and an empty box does not hold on to it.
#[test]
fn find_box_takes_and_gives_the_keyboard() {
    use egui::{Key, Modifiers};
    let f = file("focus", &["tax and sales", "more tax"]);
    let mut r = Robot::new(f.clone());
    r.settle();
    r.key(Key::F, Modifiers::COMMAND);
    for _ in 0..3 { r.frame(vec![]); }
    // Nothing typed yet: the page number can still be filled in.
    r.icon("Page number");
    r.frame(vec![Event::Text("2".into())]);
    r.key(Key::Enter, Modifiers::NONE);
    for _ in 0..30 { r.frame(vec![]); }
    assert!(r.app.find.is_empty() && r.app.cur == 1, "{:?} {}", r.app.find, r.app.cur);
    r.key(Key::F, Modifiers::COMMAND);
    for _ in 0..3 { r.frame(vec![]); }
    r.frame(vec![Event::Text("tax".into())]);
    r.key(Key::Escape, Modifiers::NONE);
    assert!(!r.app.find_open);
    // Opened again, the letters go to the box and replace the old words. They are not shortcuts.
    r.key(Key::F, Modifiers::COMMAND);
    for _ in 0..3 { r.frame(vec![]); }
    r.frame(vec![Event::Text("sales".into())]);
    for _ in 0..50 { r.frame(vec![]); if r.app.hits.len() == 1 { break; } std::thread::sleep(std::time::Duration::from_millis(10)); }
    assert!(r.app.find == "sales" && r.app.tool == crate::Tool::Select && r.app.hits.len() == 1, "{:?} {:?}", r.app.find, r.app.hits);
    // A change to the file searches all pages again.
    r.frame(vec![Event::Text("x".into())]);
    r.app.find = "tax".into();
    r.app.search();
    let tf = r.app.pages[0].1;
    r.app.comment(|d| edit::mark(d, 0, tf, &edit::Mark::Highlight(vec![[10.0, 10.0, 50.0, 20.0]]), [1.0, 1.0, 0.0]));
    for _ in 0..100 { r.frame(vec![]); if r.app.hits.len() == 2 { break; } std::thread::sleep(std::time::Duration::from_millis(10)); }
    assert_eq!(r.app.hits.len(), 2);
    let was = r.app.hit;
    r.key(Key::F3, Modifiers::NONE);
    assert_eq!(r.app.hit, 1 - was);
    r.key(Key::F3, Modifiers::SHIFT);
    assert_eq!(r.app.hit, was);
    std::fs::remove_file(f).unwrap();
}

/// The start page lists the PDFs read last, by the names they have on the disk, and opens them.
#[test]
fn start_page_lists_recent_files() {
    use crate::store;
    let dir = std::env::temp_dir().join(format!("folio-recent-{}", run()));
    std::fs::create_dir_all(&dir).unwrap();
    let (a, b) = (dir.join("First Report.pdf"), dir.join("Second.pdf"));
    for p in [&a, &b] { std::fs::write(p, sample(&["Hello"])).unwrap(); }
    let at = store::Place { page: 0, top: 0.0, zoom: None };
    for p in [&a, &b, &dir.join("gone.pdf")] { store::keep(&dir, p, at); }
    assert_eq!(store::recent(&dir, 8), [b.clone(), a.clone()]);
    assert_eq!(store::recent(&dir, 1), [b]);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn narrow_windows_keep_room_for_the_page() {
    let f = file("narrow", &["One", "Two"]);
    let mut r = Robot::new(f.clone());
    r.size = Some(egui::vec2(640.0, 480.0));
    r.icon("Contents");
    for _ in 0..5 { r.frame(vec![]); }
    assert!(r.app.sidebar && !r.app.panel_open);
    r.app.show_panel(crate::ui::Panel::All);
    for _ in 0..5 { r.frame(vec![]); }
    assert!(!r.app.sidebar && r.app.panel_open && r.noted("page 1").unwrap().width() > 250.0);
    // A wide window has room for both.
    r.size = None;
    r.icon("Pages");
    for _ in 0..5 { r.frame(vec![]); }
    assert!(r.app.sidebar && r.app.panel_open);
    std::fs::remove_file(f).unwrap();
}

/// The text of later pages arrives after the word was typed. The first match is still shown, and Enter goes to the second.
#[test]
fn find_shows_the_first_match() {
    let f = file("find", &["Nothing here", "Nor here", "The word is here", "And the word again"]);
    let mut r = Robot::new(f.clone());
    r.key(egui::Key::F, egui::Modifiers::COMMAND);
    r.frame(vec![]);
    r.frame(vec![Event::Text("word".into())]);
    for _ in 0..200 {
        r.frame(vec![]);
        if r.app.text.len() == 4 && r.app.cur == 2 { break; }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!((r.app.hits.len(), r.app.hit, r.app.cur), (2, 0, 2));
    r.key(egui::Key::Enter, Default::default());
    for _ in 0..30 { r.frame(vec![]); }
    assert_eq!((r.app.hit, r.app.cur), (1, 3));
    r.key(egui::Key::Enter, Default::default());
    for _ in 0..30 { r.frame(vec![]); }
    assert_eq!((r.app.hit, r.app.cur), (0, 2));
    std::fs::remove_file(f).unwrap();
}

#[test]
fn page_choices() {
    let pick = |from, range: &str, subset, reverse| Pick { from, range: range.into(), subset, reverse }.pages(2, 7);
    assert_eq!(pick(From::All, "", Subset::Odd, false).unwrap(), [0, 2, 4, 6]);
    assert_eq!(pick(From::All, "", Subset::Even, true).unwrap(), [5, 3, 1]);
    assert_eq!(pick(From::Current, "", Subset::Every, false).unwrap(), [2]);
    assert_eq!(pick(From::Range, "1-3, 5, 6-", Subset::Every, false).unwrap(), [0, 1, 2, 4, 5, 6]);
    assert_eq!(pick(From::Range, "-2,4-3", Subset::Every, false).unwrap(), [0, 1, 3, 2]);
    assert_eq!(pick(From::Range, "2-6", Subset::Odd, false).unwrap(), [2, 4]);
    for bad in ["", "9", "0", "x", "1-9", "-"] {
        assert!(pick(From::Range, bad, Subset::Every, false).is_err(), "{bad}");
    }
    assert!(pick(From::Current, "", Subset::Even, false).is_err());
}

#[test]
fn two_sided_by_hand() {
    let one = print::sides(&[0, 1, 2, 3, 4], 1, 1);
    let (f, b) = print::by_hand(&one, 1, false);
    assert_eq!(f, [vec![0], vec![2], vec![4]]);
    assert_eq!(b, [vec![1], vec![3], vec![]]);
    assert_eq!(print::sides(&[0, 1, 2], 2, 2), [vec![0, 1], vec![2], vec![0, 1], vec![2]]);
}

/// A scan of several pages in one TIFF file gives all of its pages, and plain pictures are kept exactly.
#[test]
fn every_page_of_a_tiff() {
    let mut f = b"II*\0\0\0\0\0".to_vec();
    let mut link = 4;
    for shade in [0u8, 255, 128] {
        let data = f.len() as u32;
        f.extend([shade; 64]);
        let at = f.len() as u32;
        f[link..link + 4].copy_from_slice(&at.to_le_bytes());
        let tags: [(u16, u32); 9] = [(256, 8), (257, 8), (258, 8), (259, 1), (262, 1), (273, data), (277, 1), (278, 8), (279, 64)];
        f.extend((tags.len() as u16).to_le_bytes());
        for (tag, v) in tags {
            f.extend(tag.to_le_bytes());
            f.extend([4, 0, 1, 0, 0, 0]);
            f.extend(v.to_le_bytes());
        }
        link = f.len();
        f.extend([0; 4]);
    }
    let p = std::env::temp_dir().join(format!("folio-test-{}-pages.tif", run()));
    std::fs::write(&p, f).unwrap();
    let done = AtomicUsize::new(0);
    let b = Arc::new(convert::pictures(&[p.clone(), p.clone()], &done, &AtomicBool::new(false)).unwrap());
    assert_eq!((engine::page_info(&b).unwrap().len(), done.load(std::sync::atomic::Ordering::Relaxed)), (6, 2));
    let d = edit::load(&b).unwrap();
    let pictures: Vec<&Stream> = d.objects.values().filter_map(|o| o.as_stream().ok()).filter(|s| s.dict.has(b"Width")).collect();
    assert!(pictures.iter().all(|s| s.dict.get(b"Filter").unwrap().as_name().unwrap() == b"FlateDecode"));
    // Each page shows its own picture.
    let pdf = engine::open(&b).unwrap();
    let shade = |n: usize| engine::raster(&pdf.pages()[n], &hayro::RenderCache::new(), 1.0).2[1];
    assert!(shade(0) < 20 && shade(1) > 235 && (shade(2) as i32 - 128).abs() < 20 && shade(3) < 20, "{} {} {}", shade(0), shade(1), shade(2));
    assert!(convert::pictures(&[p.clone()], &done, &AtomicBool::new(true)).is_err());
    std::fs::remove_file(p).unwrap();
}

/// Words read from a scan in Russian, Greek, Polish or Japanese are kept as they are, in one shared font.
#[test]
fn text_layer_holds_any_writing() {
    let b = Arc::new(sample(&["", ""]));
    let tf = engine::page_info(&b).unwrap()[0].1;
    let word = |s: &str, x: f32, y: f32| ocr::Word { s: s.into(), from: [x, y], to: [x + 80.0, y], size: 14.0 };
    let words = [word("Привет", 72.0, 100.0), word("Ελλάδα", 172.0, 100.0), word("Łódź", 72.0, 140.0), word("plain (text)", 172.0, 140.0), word("日本語", 72.0, 180.0)];
    let mut d = edit::load(&b).unwrap();
    for n in 0..2 {
        assert_eq!(edit::text_layer(&mut d, n, tf, &words).unwrap(), 0);
    }
    let out = Arc::new(edit::save(&mut d).unwrap());
    for n in 0..2 {
        assert_eq!(text(&out, n).split_whitespace().collect::<Vec<_>>().join(" "), "Привет Ελλάδα Łódź plain (text) 日本語");
    }
    // The letters lie on the word they belong to.
    let c = chars(&out, 0);
    let (first, last) = (c.iter().find(|c| c.s == "П").unwrap(), c.iter().find(|c| c.s == "т").unwrap());
    assert!((first.r[0] - 72.0).abs() < 2.0 && (last.r[2] - 152.0).abs() < 3.0, "{:?} {:?}", first.r, last.r);
    let d = edit::load(&out).unwrap();
    let fonts = d.objects.values().filter(|o| o.as_dict().is_ok_and(|f| f.get(b"Subtype").and_then(lopdf::Object::as_name).is_ok_and(|s| s == b"Type0"))).count();
    assert_eq!(fonts, 1);
}

fn ocr_all(b: &Arc<Vec<u8>>, skip: bool) -> Vec<(usize, Vec<ocr::Word>)> {
    let pages: Vec<usize> = (0..engine::page_info(b).unwrap().len()).collect();
    ocr::run(b, &pages, "en-US", skip, &AtomicUsize::new(0), &AtomicBool::new(false)).unwrap()
}

/// Print text to a picture, make a PDF from it, then read the text back.
#[test]
fn scan_becomes_searchable() {
    let dir = std::env::temp_dir().join(format!("folio-ocr-{}", run()));
    std::fs::create_dir_all(&dir).unwrap();
    let original = Arc::new(sample(&["The quick brown fox", "jumps over (seven) dogs"]));
    let names = convert::image_names(&dir, "scan", &[0, 1], To::Png).unwrap();
    convert::images(&original, &[0, 1], &names, 200.0, &AtomicUsize::new(0), &AtomicBool::new(false)).unwrap();
    assert!(convert::image_names(&dir, "scan", &[0], To::Png).is_err(), "must not replace files");
    let scan = Arc::new(convert::from_images(&names).unwrap());
    assert_eq!(text(&scan, 0), "");
    let mut d = edit::load(&scan).unwrap();
    let info = engine::page_info(&scan).unwrap();
    for (n, words) in ocr_all(&scan, true) {
        assert_eq!(edit::text_layer(&mut d, n, info[n].1, &words).unwrap(), 0);
    }
    let out = Arc::new(edit::save(&mut d).unwrap());
    assert_eq!(text(&out, 0).trim(), "The quick brown fox");
    assert_eq!(text(&out, 1).trim(), "jumps over (seven) dogs");
    // The invisible text sits on the picture of the text. Both pages have the same shape.
    let k = info[0].0[0] / 612.0;
    let (a, b) = (chars(&original, 0), chars(&out, 0));
    for i in [0, 4, 16] {
        assert_eq!(a[i].s, b[i].s);
        for side in 0..4 {
            assert!((a[i].r[side] * k - b[i].r[side]).abs() < 4.0, "{i}: {:?} {:?}", a[i], b[i]);
        }
    }
    assert!(ocr_all(&out, true).is_empty(), "pages with text are skipped");

    // A crooked scan: the text layer must follow the slope of the line.
    let mut d = edit::load(&sample(&["The quick brown fox jumps over"])).unwrap();
    let page = edit::pages(&d)[0];
    let c = d.get_page_contents(page)[0];
    let tilt = "0.9986 0.0523 -0.0523 0.9986 0 -20 cm BT /F1 18 Tf 72 640 Td (The quick brown fox jumps over) Tj ET 1 0 0 1 0 -80 cm BT /F1 18 Tf 72 640 Td (a lazy dog on a crooked page) Tj ET";
    d.objects.insert(c, lopdf::Stream::new(lopdf::Dictionary::new(), tilt.as_bytes().to_vec()).into());
    let tilted = Arc::new(edit::save(&mut d).unwrap());
    let name = [dir.join("tilted.jpg")];
    convert::images(&tilted, &[0], &name, 200.0, &AtomicUsize::new(0), &AtomicBool::new(false)).unwrap();
    let scan = Arc::new(convert::from_images(&name).unwrap());
    let mut d = edit::load(&scan).unwrap();
    edit::text_layer(&mut d, 0, engine::page_info(&scan).unwrap()[0].1, &ocr_all(&scan, true)[0].1).unwrap();
    let out = Arc::new(edit::save(&mut d).unwrap());
    let read = text(&out, 0).replace(" \n", "\n");
    assert_eq!(read.trim(), "The quick brown fox jumps over\na lazy dog on a crooked page");
    let (a, b) = (chars(&tilted, 0), chars(&out, 0));
    for i in [0, 10, 26] {
        assert!((a[i].r[0] * k - b[i].r[0]).abs() < 4.0 && (a[i].r[3] * k - b[i].r[3]).abs() < 4.0, "{i}: {:?} {:?}", a[i], b[i]);
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn conversions() {
    let b = Arc::new(sample(&["First & <page>", "Second page"]));
    let run = |pages: &[usize], to| dialogs::document(&b, pages, to, &AtomicUsize::new(0), &AtomicBool::new(false));
    assert_eq!(String::from_utf8(run(&[1, 0], To::Text).unwrap()).unwrap(), "Second page\r\n\r\nFirst & <page>");
    let docx = run(&[0, 1], To::Word).unwrap();
    assert!(inside_zip(&docx).contains("First &amp; &lt;page&gt;"));
    if let Ok(p) = std::env::var("FOLIO_DOCX") { std::fs::write(p, docx).unwrap(); }
    assert_eq!(text(&run(&[1], To::Pdf).unwrap(), 0).trim(), "Second page");
}

/// Needs the "Microsoft Print to PDF" printer. Run with: ./build.ps1 test --ignored
#[test]
#[ignore]
fn print_subsets_to_file() {
    // Every printer must be able to list its papers and draw a preview.
    let b = Arc::new(sample(&["one"]));
    for p in print::printers().0 {
        let (sizes, set) = (print::sizes(&p), print::settings(&p, None, false));
        let v = print::preview(&b, &p, set.as_ref(), &[0], &Default::default()).map(|v| (v.mm, v.scale));
        println!("{p}: {} papers, {:?}, {v:?}", sizes.len(), sizes.iter().take(4).map(|s| &s.name).collect::<Vec<_>>());
    }
    assert!(print::sizes("Microsoft Print to PDF").iter().any(|s| s.id == 9 && s.name.contains("210 × 297")));
    let lines = ["Page one", "Page two", "Page three", "Page four", "Page five"];
    let b = Arc::new(sample(&lines));
    let go = |sides: &[Vec<usize>], layout: print::Layout, paper: Option<i16>| {
        let out = std::env::temp_dir().join(format!("folio-print-{}-{}-{paper:?}-{}.pdf", run(), layout.per_side(), sides.len()));
        let _ = std::fs::remove_file(&out);
        let job = print::Job {
            printer: "Microsoft Print to PDF".into(),
            settings: print::settings("Microsoft Print to PDF", None, false).map(|s| s.with("Microsoft Print to PDF", paper, None)),
            name: "Folio test".into(),
            sides: sides.to_vec(),
            layout,
            max_dpi: 300.0,
            output: Some(out.clone()),
        };
        print::run(&b, &job, &AtomicUsize::new(0), &AtomicBool::new(false)).unwrap();
        // The spooler writes the file shortly after the job ends.
        for _ in 0..100 {
            if let Ok(d) = std::fs::read(&out) {
                let d = Arc::new(d);
                if engine::page_info(&d).is_ok_and(|p| !p.is_empty()) {
                    std::fs::remove_file(&out).unwrap();
                    let read: Vec<String> = ocr_all(&d, false).iter().map(|p| p.1.iter().map(|w| w.s.clone()).collect::<Vec<_>>().join(" ")).collect();
                    return (read, d);
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        panic!("nothing was printed");
    };
    let run = |pages: &[usize], layout: print::Layout, paper| go(&print::sides(pages, layout.per_side(), 1), layout, paper);
    let one = print::Layout::default();
    let even = Pick { subset: Subset::Even, ..Default::default() }.pages(0, 5).unwrap();
    assert_eq!(run(&even, one, None).0, ["Page two", "Page four"]);
    let odd = Pick { subset: Subset::Odd, reverse: true, ..Default::default() }.pages(0, 5).unwrap();
    assert_eq!(run(&odd, print::Layout { scale: Scale::Actual, ..one }, None).0, ["Page five", "Page three", "Page one"]);
    let (two_up, d) = run(&[0, 1, 2], one.sheet_of(2), Some(9));
    // Two upright pages share an A4 sheet on its side.
    let size = |d: &Arc<Vec<u8>>| engine::page_info(d).unwrap().iter().map(|p| p.0.map(|v| (v / 72.0 * 25.4).round() as i32)).collect::<Vec<_>>();
    assert_eq!(size(&d), [[297, 210]; 2]);
    assert!(two_up[0].contains("Page one") && two_up[0].contains("Page two"), "{two_up:?}");
    // Another paper, and an orientation that was asked for.
    let (_, d) = run(&[0], one, Some(11));
    assert_eq!(size(&d), [[148, 210]]);
    let (four, d) = run(&[0, 1, 2, 3, 4], print::Layout { turn: Turn::Landscape, border: true, ..one.sheet_of(4) }, Some(8));
    assert_eq!(size(&d), [[420, 297]; 2]);
    if let Ok(p) = std::env::var("FOLIO_PRINT") { std::fs::write(p, &d[..]).unwrap(); }
    assert!(four[0].contains("Page four") && four[1].contains("Page five"), "{four:?}");
    // A booklet sheet on its side: the last page left of the first, then the second left of the third.
    let l = print::Layout { cols: 2, swap: false, turn: Turn::Landscape, ..one };
    let printed = go(&print::booklet(&[0, 1, 2, 3]), l, Some(9));
    assert_eq!(size(&printed.1), [[297, 210]; 2]);
    assert!(printed.0[0].find("four") < printed.0[0].find("one") && printed.0[1].find("two") < printed.0[1].find("three"), "{:?}", printed.0);
}

/// Needs Microsoft Word. Run with: ./build.ps1 test --ignored
#[test]
#[ignore]
fn word_to_pdf_and_back() {
    let b = Arc::new(sample(&["Made by Folio", "Second page"]));
    let docx = dialogs::document(&b, &[0, 1], To::Word, &AtomicUsize::new(0), &AtomicBool::new(false)).unwrap();
    let f = std::env::temp_dir().join(format!("folio word & $test {}.docx", run()));
    std::fs::write(&f, docx).unwrap();
    let pdf = convert::from_word(&f);
    std::fs::remove_file(&f).unwrap();
    let pdf = pdf.unwrap();
    assert_eq!((text(&pdf, 0).trim(), text(&pdf, 1).trim()), ("Made by Folio", "Second page"));
}

/// Stopping closes the unseen copy of Word that was started, and no other.
#[test]
#[ignore]
fn stopping_word_closes_it() {
    let count = || String::from_utf8_lossy(&std::process::Command::new("tasklist").args(["/FI", "IMAGENAME eq WINWORD.EXE", "/NH"]).output().unwrap().stdout).matches("WINWORD").count();
    let b = Arc::new(sample(&["Made by Folio"]));
    let f = std::env::temp_dir().join(format!("folio-stop-{}.docx", run()));
    std::fs::write(&f, dialogs::document(&b, &[0], To::Word, &AtomicUsize::new(0), &AtomicBool::new(false)).unwrap()).unwrap();
    let before = count();
    let stop = Arc::new(AtomicBool::new(false));
    let (s, g) = (stop.clone(), f.clone());
    let job = std::thread::spawn(move || convert::word(&g, &s));
    // Long enough for Word to have started, and too short for it to finish with certainty.
    for _ in 0..200 {
        if count() > before { break; }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let r = job.join().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(1500));
    println!("{:?}, Word before {before} and after {}", r.as_ref().map(|b| b.len()), count());
    assert!(count() <= before && (r.is_ok() || r.unwrap_err().starts_with("Stopped")));
    std::fs::remove_file(&f).unwrap();
}

#[test]
fn print_dialog_choices() {
    let f = file("print", &["one", "two", "three", "four", "five"]);
    let mut r = Robot::new(f.clone());
    r.press("Print");
    r.press("Odd only");
    assert_eq!(r.app.pick.pages(0, 5).unwrap(), [0, 2, 4]);
    r.press("Even only");
    r.press("Reverse order");
    assert_eq!(r.app.pick.pages(0, 5).unwrap(), [3, 1]);
    r.press("Both sides by hand");
    r.press("2");
    r.press("Landscape");
    let printed = |r: &Robot| {
        let Some(dialogs::Dialog::Print(p)) = &r.app.dialog else { panic!("closed") };
        (p.layout, p.sides == dialogs::Sides::ByHand, p.seen.as_ref().map(|s| s.1), p.sizes.len())
    };
    // Wait until the preview shows the sheet on its side.
    for _ in 0..300 {
        r.frame(vec![]);
        if printed(&r).2.is_some_and(|mm| mm.0 > mm.1) || printed(&r).3 == 0 { break; }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let (l, by_hand, mm, papers) = printed(&r);
    assert!(l.per_side() == 2 && l.turn == Turn::Landscape && by_hand);
    assert!(papers == 0 || mm.is_some_and(|mm| mm.0 > mm.1), "{mm:?}");
    r.press("1");
    r.press("Actual size");
    assert_eq!(printed(&r).0.scale, Scale::Actual);
    // Shortcuts must not reach the page behind the dialog.
    r.key(egui::Key::H, Default::default());
    assert!(r.app.tool == crate::Tool::Select);
    r.press("Cancel");
    r.frame(vec![]);
    assert!(r.app.dialog.is_none() && r.app.work.is_none());
    std::fs::remove_file(f).unwrap();
}

/// A page of 200 by 300 points with a black square in its top left corner.
fn cornered() -> Arc<Vec<u8>> {
    let mut d = edit::load(&page_with("0 g 0 0 m 0 260 40 40 re f", vec![])).unwrap();
    let id = edit::pages(&d)[0];
    d.get_dictionary_mut(id).unwrap().set("MediaBox", vec![0.into(), 0.into(), 200.into(), 300.into()]);
    Arc::new(edit::save(&mut d).unwrap())
}

#[test]
fn pages_on_paper() {
    let one = print::Layout::default();
    let (up, wide, a4) = ((200.0, 300.0), (300.0, 200.0), (210.0, 297.0));
    let at = |l: print::Layout, page| l.arrange(page, a4);
    assert_eq!((at(one, up), at(one, wide)), ((1, 1, false), (1, 1, true)));
    assert_eq!((at(one.sheet_of(2), up), at(one.sheet_of(2), wide)), ((2, 1, true), (1, 2, false)));
    assert_eq!(at(one.sheet_of(4), up), (2, 2, false));
    assert_eq!(at(print::Layout { turn: Turn::Portrait, ..one.sheet_of(6) }, up), (2, 3, false));
    assert_eq!(at(print::Layout { turn: Turn::Landscape, ..one }, up), (1, 1, true));
    // Typed rows and columns stay as they are.
    assert_eq!(at(print::Layout { cols: 3, rows: 1, swap: false, ..one }, up), (3, 1, true));
    assert_eq!([1, 2, 4, 6, 9, 16].map(|n| one.sheet_of(n).per_side()), [1, 2, 4, 6, 9, 16]);

    // Draw on paper of 400 by 600 points, at 72 dpi, and measure the black squares.
    let b = cornered();
    let pdf = engine::open(&b).unwrap();
    let paper = print::Paper { w: 400, h: 600, dpi: 72.0, full: (400.0, 600.0), from: (0.0, 0.0) };
    let ink = |l: print::Layout, side: &[usize]| -> Option<[usize; 4]> {
        let px = print::compose(&pdf, &hayro::RenderCache::new(), side, &l, &paper);
        let on: Vec<_> = (0..400 * 600).filter(|i| px[i * 3] < 60).map(|i| (i % 400, i / 400)).collect();
        Some([on.iter().map(|p| p.0).min()?, on.iter().map(|p| p.1).min()?, on.iter().map(|p| p.0).max()? + 1, on.iter().map(|p| p.1).max()? + 1])
    };
    let scaled = |s| ink(print::Layout { scale: s, ..one }, &[0]).unwrap();
    assert_eq!(scaled(Scale::Fit), [0, 0, 80, 80]);
    assert_eq!(scaled(Scale::Actual), [100, 150, 140, 190]);
    assert_eq!(scaled(Scale::Shrink), [100, 150, 140, 190]);
    assert_eq!(scaled(Scale::Percent(50.0)), [150, 225, 170, 245]);
    // Twice as large as the paper: only the middle is printed.
    assert_eq!(ink(print::Layout { scale: Scale::Percent(400.0), ..one }, &[0]), None);
    // On paper lying on its side the page is turned, so its top left corner is at the top right.
    let side = ink(print::Layout { turn: Turn::Landscape, ..one }, &[0]).unwrap();
    assert!(side[2] == 400 && side[1] > 100, "{side:?}");
    // Four on a sheet: the order decides which corner a lone page gets.
    let four = |order| { let p = ink(print::Layout { order, ..one.sheet_of(4) }, &[0]).unwrap(); (p[0] >= 200, p[1] >= 300) };
    assert_eq!((four(Order::Across), four(Order::AcrossBack)), ((false, false), (true, false)));
    let second = |order| { let p = ink(print::Layout { order, ..one.sheet_of(4) }, &[0, 0]).unwrap(); (p[2] > 200, p[3] > 300) };
    assert_eq!((second(Order::Across), second(Order::Down)), ((true, false), (false, true)));
}

/// Turning a page for reading leaves the file alone, and marks still land where they were drawn.
#[test]
fn turn_while_reading() {
    let f = file("turn", &["Hello Folio", "second page"]);
    let mut r = Robot::new(f.clone());
    let before = r.app.bytes.clone().unwrap();
    for turn in 1..=3u8 {
        r.key(egui::Key::R, egui::Modifiers::COMMAND);
        for _ in 0..5 { r.frame(vec![]); }
        assert_eq!(r.app.turns, [turn, 0]);
        let page = r.noted("page 1").unwrap();
        assert_eq!(page.width() > page.height(), turn % 2 == 1);
        let q = r.app.spot(0, page.min, r.app.zoom);
        let back = q.at(q.pos([73.0, 86.0]));
        assert!((back[0] - 73.0).abs() < 0.1 && (back[1] - 86.0).abs() < 0.1, "{back:?}");
    }
    r.icon("Turn page");
    assert_eq!(r.app.turns, [0, 0]);
    r.key(egui::Key::R, egui::Modifiers::COMMAND);
    for _ in 0..5 { r.frame(vec![]); }
    // Select and highlight on the turned page.
    let (a, b) = (r.at(73.0, 86.0), r.at(124.0, 86.0));
    assert!((a.x - b.x).abs() < 1.0 && b.y > a.y);
    r.drag(a, b);
    assert_eq!(r.app.copied().as_deref(), Some("Hello"));
    assert!(!r.app.dirty && Arc::ptr_eq(&before, r.app.bytes.as_ref().unwrap()));
    r.key(egui::Key::H, Default::default());
    r.drag(a, b);
    let d = edit::load(r.app.bytes.as_ref().unwrap()).unwrap();
    let id = edit::pages(&d)[0];
    assert!(edit::inherited(&d, id, b"Rotate").is_none_or(|o| o.as_i64().unwrap() == 0));
    assert_eq!((r.annots(), r.app.turns.clone()), (1, vec![1, 0]));
    // Typing needs the page upright.
    r.key(egui::Key::T, Default::default());
    r.click(r.at(100.0, 300.0));
    assert_eq!(r.app.turns, [0, 0]);
    let at = r.app.typing.as_ref().unwrap().1;
    assert!((at[0] - 100.0).abs() < 1.0 && (at[1] - 300.0).abs() < 1.0, "{at:?}");
    r.key(egui::Key::Escape, Default::default());
    r.icon("Menu");
    r.press("Turn all pages left");
    assert_eq!(r.app.turns, [3, 3]);
    // Messages go away by themselves.
    r.app.msg = "Hello".into();
    for _ in 0..200 { r.frame(vec![]); }
    assert!(r.app.msg.is_empty());
    std::fs::remove_file(f).unwrap();
}

/// Every tool in the panel opens what it says.
#[test]
fn find_the_tools() {
    use crate::ui::Panel;
    let f = file("panel", &["one", "two", "three"]);
    let mut r = Robot::new(f.clone());
    for (name, p) in [("Edit", Panel::Edit), ("Comment", Panel::Comment), ("Organize", Panel::Organize), ("Sign", Panel::Sign), ("Convert", Panel::Convert), ("Redact", Panel::Redact), ("Create", Panel::Create)] {
        r.press(name);
        assert_eq!(r.app.panel, p);
        r.icon("Back to all tools");
        assert_eq!(r.app.panel, Panel::All);
    }
    r.press("Convert");
    r.press("To text…");
    assert!(matches!(r.app.dialog, Some(dialogs::Dialog::Convert { to: To::Text, .. })));
    r.press("Cancel");
    r.press("Organize");
    r.press("Move down");
    r.settle();
    assert!(text(r.app.bytes.as_ref().unwrap(), 0).contains("two"));
    r.icon("Undo");
    r.settle();
    r.icon("Close panel");
    assert!(!r.app.panel_open);
    r.icon("Pages");
    assert!(r.app.sidebar);
    r.icon("Previous page");
    let wide = r.app.zoom;
    r.icon("Fit width");
    for _ in 0..30 { r.frame(vec![]); }
    assert!(r.app.whole && r.app.zoom < wide);
    let page = r.noted("page 1").unwrap();
    assert!(page.height() < 754.0, "{page:?}");
    r.icon("Next page");
    for _ in 0..30 { r.frame(vec![]); }
    assert_eq!(r.app.cur, 1);
    std::fs::remove_file(f).unwrap();
}

/// From a picture to searchable text, using only the interface.
#[test]
fn ocr_from_the_window() {
    let dir = std::env::temp_dir().join(format!("folio-ui-{}", run()));
    std::fs::create_dir_all(&dir).unwrap();
    let b = Arc::new(sample(&["Invoice number 4821"]));
    let names = convert::image_names(&dir, "photo", &[0], To::Jpeg).unwrap();
    convert::images(&b, &[0], &names, 200.0, &AtomicUsize::new(0), &AtomicBool::new(false)).unwrap();
    // Opening a picture makes a new, unsaved PDF.
    let before = file("photo", &["one page"]);
    let mut r = Robot::new(before.clone());
    r.key(egui::Key::R, egui::Modifiers::COMMAND);
    assert_eq!(r.app.turns, [1]);
    r.app.request_open(vec![names[0].clone()]);
    for _ in 0..500 {
        r.frame(vec![]);
        if r.app.work.is_none() { break; }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    r.settle();
    std::fs::remove_file(before).unwrap();
    assert!(r.app.dirty && r.app.path.is_none() && r.app.turns == [0]);
    r.press("Scan (OCR)");
    r.press("Recognize");
    for _ in 0..500 {
        r.frame(vec![]);
        if r.app.work.is_none() { break; }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    r.settle();
    assert_eq!(text(r.app.bytes.as_ref().unwrap(), 0).trim(), "Invoice number 4821");
    assert!(r.app.msg.starts_with("Recognized 3 words on 1 page."), "{}", r.app.msg);
    std::fs::remove_dir_all(dir).unwrap();
}

/// A page with a heading, a picture, a table with a merged heading row, an empty chart grid and a last line.
fn rich() -> Arc<Vec<u8>> {
    let mut d = edit::load(&sample(&["Report"])).unwrap();
    let px: Vec<u8> = (0..40 * 20).flat_map(|i| [(i % 40 * 6) as u8, (i / 40 * 12) as u8, 90]).collect();
    let img = d.add_object(Stream::new(
        dictionary! { "Type" => "XObject", "Subtype" => "Image", "Width" => 40, "Height" => 20, "ColorSpace" => "DeviceRGB", "BitsPerComponent" => 8 },
        px,
    ));
    let page = d.get_pages()[&1];
    let mut c = String::from("BT /F1 24 Tf 72 700 Td (Report) Tj ET q 200 0 0 100 72 580 cm /Im1 Do Q 1 w ");
    // Rows at 540, 520, 500, 470; columns at 72, 172, 272. The first row is one wide cell.
    for y in [540, 520, 500, 470] {
        c += &format!("72 {y} m 272 {y} l S ");
    }
    c += "72 470 m 72 540 l S 272 470 m 272 540 l S 171.5 470 1 50 re f ";
    for (x, y, s) in [(76, 526, "Prices"), (76, 506, "Item"), (176, 506, "Cost"), (76, 488, "Red"), (176, 488, "12.50"), (76, 476, "paint")] {
        c += &format!("BT /F1 10 Tf {x} {y} Td ({s}) Tj ET ");
    }
    for i in 0..6 {
        c += &format!("72 {0} m 272 {0} l S {1} 300 m {1} 400 l S ", 300 + i * 20, 72 + i * 40);
    }
    c += "BT /F1 12 Tf 72 200 Td (The end) Tj ET";
    let c = d.add_object(Stream::new(dictionary! {}, c.into_bytes()));
    let mut res = d.get_dictionary(d.get_pages()[&1]).unwrap().clone();
    let parent = res.get(b"Parent").unwrap().as_reference().unwrap();
    let mut r = d.get_dictionary(parent).unwrap().get(b"Resources").unwrap().as_dict().unwrap().clone();
    r.set("XObject", dictionary! { "Im1" => img });
    res.set("Resources", r);
    res.set("Contents", c);
    d.objects.insert(page, res.into());
    Arc::new(edit::save(&mut d).unwrap())
}

/// The text files in a Word file, one after the other, each with its name in front.
fn inside_zip(z: &[u8]) -> String {
    use std::io::Read;
    let (mut out, mut at) = (String::new(), 0);
    let num = |a: usize, n: usize| z[a..a + n].iter().rev().fold(0usize, |v, b| v << 8 | *b as usize);
    while z[at..].starts_with(b"PK\x03\x04") {
        let (size, from) = (num(at + 18, 4), at + 30 + num(at + 26, 2));
        let name = String::from_utf8_lossy(&z[at + 30..from]);
        let mut s = vec![];
        if num(at + 8, 2) == 8 {
            flate2::read::DeflateDecoder::new(&z[from..from + size]).read_to_end(&mut s).unwrap();
            assert_eq!(s.len(), num(at + 22, 4));
        }
        out += &format!("\n[{name}]\n{}", String::from_utf8(s).unwrap());
        at = from + size;
    }
    out
}

fn to_word(b: &Arc<Vec<u8>>, pages: &[usize]) -> Result<Vec<u8>, String> {
    dialogs::document(b, pages, To::Word, &AtomicUsize::new(0), &AtomicBool::new(false))
}

#[test]
fn word_keeps_pictures_and_tables() {
    use crate::word::Block;
    let b = rich();
    let v = laid(&b);
    let [Block::Text(a), Block::Picture(p), Block::Table(t), Block::Picture(_), Block::Text(z)] = &v[..] else { panic!("{:?}", kinds(&b)) };
    assert_eq!((a.text().as_str(), z.text().as_str()), ("Report", "The end"));
    assert!((p.r[2] - p.r[0] - 200.0).abs() < 1.0 && (p.r[3] - p.r[1] - 100.0).abs() < 1.0);
    let img = image::load_from_memory(&p.data).unwrap();
    assert!(img.width().abs_diff(556) < 3 && img.height().abs_diff(278) < 3);
    let cells: Vec<_> = t
        .cells
        .iter()
        .map(|c| (c.at, c.blocks.iter().map(said).collect::<Vec<_>>().join("|")))
        .collect();
    let want = [([0, 0, 1, 2], "Prices"), ([1, 0, 1, 1], "Item"), ([1, 1, 1, 1], "Cost"), ([2, 0, 1, 1], "Red|paint"), ([2, 1, 1, 1], "12.50")];
    assert_eq!(cells, want.map(|(a, s)| (a, s.to_string())));
    let x = inside_zip(&to_word(&b, &[0, 0]).unwrap());
    assert_eq!((x.matches("<w:tbl>").count(), x.matches("<w:drawing>").count(), x.matches("<w:pageBreakBefore/>").count()), (2, 4, 1));
    // A scan without text still asks for OCR.
    let dir = std::env::temp_dir().join(format!("folio-scan-{}", run()));
    std::fs::create_dir_all(&dir).unwrap();
    let names = convert::image_names(&dir, "s", &[0], To::Png).unwrap();
    convert::images(&b, &[0], &names, 100.0, &AtomicUsize::new(0), &AtomicBool::new(false)).unwrap();
    let scan = Arc::new(convert::from_images(&names).unwrap());
    std::fs::remove_dir_all(dir).unwrap();
    assert!(to_word(&scan, &[0]).unwrap_err().contains("OCR"));
}

/// Word opens our file, and a table and picture survive PDF, Word, PDF, Word. Writes the files to FOLIO_KEEP if set.
#[test]
#[ignore]
fn word_reads_tables_and_pictures() {
    use crate::word::Block;
    let dir = std::env::temp_dir().join(format!("folio-rich-{}", run()));
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join("rich.docx");
    std::fs::write(&f, to_word(&rich(), &[0]).unwrap()).unwrap();
    let again = Arc::new(convert::from_word(&f).unwrap());
    if let Some(k) = std::env::var_os("FOLIO_KEEP").map(PathBuf::from) {
        std::fs::write(k.join("rich.pdf"), &rich()[..]).unwrap();
        std::fs::copy(&f, k.join("rich.docx")).unwrap();
        std::fs::write(k.join("again.pdf"), &again[..]).unwrap();
    }
    std::fs::remove_dir_all(dir).unwrap();
    let pdf = engine::open(&again).unwrap();
    assert_eq!(pdf.pages().len(), 1);
    let s = laid(&again);
    assert!(s.iter().any(|b| matches!(b, Block::Picture(_))));
    let t = s.iter().find_map(|b| if let Block::Table(t) = b { Some(t) } else { None }).unwrap();
    assert_eq!(t.cells.iter().map(|c| c.at).collect::<Vec<_>>(), [[0, 0, 1, 2], [1, 0, 1, 1], [1, 1, 1, 1], [2, 0, 1, 1], [2, 1, 1, 1]]);
}

/// Converts FOLIO_IN to FOLIO_OUT, for looking at real files.
#[test]
#[ignore]
fn convert_given_file() {
    let (Some(i), Some(o)) = (std::env::var_os("FOLIO_IN"), std::env::var_os("FOLIO_OUT")) else { return };
    let b = Arc::new(std::fs::read(i).unwrap());
    let n = engine::page_info(&b).unwrap().len();
    let t = std::time::Instant::now();
    std::fs::write(&o, to_word(&b, &(0..n).collect::<Vec<_>>()).unwrap()).unwrap();
    println!("{n} pages in {:?}", t.elapsed());
    if let Some(k) = std::env::var_os("FOLIO_BACK") {
        std::fs::write(k, &convert::from_word(std::path::Path::new(&o)).unwrap()[..]).unwrap();
    }
}

/// One page holding only the given drawing commands. F1 is Helvetica.
fn page_of(c: &str) -> Arc<Vec<u8>> {
    let mut d = edit::load(&sample(&["x"])).unwrap();
    let id = d.add_object(Stream::new(dictionary! {}, c.as_bytes().to_vec()));
    let page = d.get_pages()[&1];
    d.get_object_mut(page).unwrap().as_dict_mut().unwrap().set("Contents", id);
    Arc::new(edit::save(&mut d).unwrap())
}

/// The first page as it goes to Word.
fn laid(b: &Arc<Vec<u8>>) -> Vec<crate::word::Block> {
    let pdf = engine::open(b).unwrap();
    let mut book = crate::word::Book::default();
    let mut raw = crate::word::read(&pdf.pages()[0], &hayro::RenderCache::new(), &Default::default(), &[], &mut book);
    let area = raw.segs.iter().fold([f32::MAX, f32::MIN], |a, s| [a[0].min(s.r[0]), a[1].max(s.r[2])]);
    crate::word::blocks(&mut raw, area, &mut book)
}

fn said(b: &crate::word::Block) -> String {
    use crate::word::Block;
    match b {
        Block::Text(p) => p.text(),
        Block::Picture(_) => "PICTURE".into(),
        Block::Table(_) => "TABLE".into(),
        Block::Rule(..) => "LINE".into(),
        Block::Columns(c) => c.parts.iter().map(|p| p.blocks.iter().map(said).collect::<Vec<_>>().join(" / ")).collect::<Vec<_>>().join(" || "),
    }
}

fn kinds(b: &Arc<Vec<u8>>) -> Vec<String> {
    laid(b).iter().map(said).collect()
}

#[test]
fn drawings_become_pictures() {
    let say = |x: i32, y: i32, s: &str| format!("BT /F1 10 Tf {x} {y} Td ({s}) Tj ET ");
    let long = "This is a full line of running text that goes across the page before the chart";
    // A line chart with axis numbers and a title, between two paragraphs.
    let mut c = say(72, 700, long) + &say(72, 688, "and ends here.");
    c += "100 500 m 100 670 l S 100 500 m 300 500 l S 1 0 0 RG 100 510 m 150 600 l 200 560 l 250 640 l 300 620 l S 0 G ";
    c += &(say(84, 500, "0") + &say(80, 660, "50") + &say(98, 488, "Jan") + &say(290, 488, "May") + &say(180, 474, "Month"));
    c += &(say(72, 455, "Figure 1. Sales by month") + &say(72, 430, long));
    assert_eq!(kinds(&page_of(&c)), [&format!("{long} and ends here."), "PICTURE", "Figure 1. Sales by month", long]);
    // Bars only.
    let mut c = say(72, 700, long);
    for (i, h) in [40, 90, 60, 120].iter().enumerate() {
        c += &format!("0.2 0.5 0.8 rg {} 500 20 {h} re f 0 g ", 100 + i * 40);
    }
    c += &say(100, 489, "Q1");
    assert_eq!(kinds(&page_of(&c)), [long, "PICTURE"]);
    // Boxes joined by an arrow.
    let c = "100 600 80 30 re S 260 600 80 30 re S 180 615 m 252 615 l S 252 611 m 260 615 l 252 619 l f ".to_string() + &say(120, 612, "Start") + &say(285, 612, "Stop");
    assert_eq!(kinds(&page_of(&c)), ["PICTURE"]);
    // Pie slices with a number inside, and bars standing far apart.
    let c = "1 0 0 rg 200 600 m 200 660 l 233 660 260 633 260 600 c h f 0 0 1 rg 200 600 m 260 600 l 260 567 233 540 200 540 c h f 0 g ".to_string() + &say(215, 620, "60%") + &say(215, 570, "40%");
    assert_eq!(kinds(&page_of(&c)), ["PICTURE"]);
    let c = "0 0 1 rg 100 500 30 60 re f 175 500 30 90 re f 250 500 30 40 re f 325 500 30 70 re f 0 g ";
    assert_eq!(kinds(&page_of(c)), ["PICTURE"]);
    // Lines over a legend, and axis marks away from the bars.
    let c = "0 0 1 RG 100 500 m 150 530 l 200 560 l 250 600 l 300 640 l S 0 G ".to_string() + &say(120, 620, "Plan");
    assert_eq!(kinds(&page_of(&c)), ["PICTURE"]);
    let mut c = "0 0 1 rg 100 500 30 60 re f 140 500 30 90 re f 180 500 30 40 re f 0 g 82 500 m 86 500 l S 82 540 m 86 540 l S ".to_string();
    c += &(say(74, 497, "0") + &say(74, 537, "5"));
    assert_eq!(kinds(&page_of(&c)), ["PICTURE"]);
    // A pen circle around a word in a line leaves the text alone.
    let c = say(72, 700, long) + "150 703 m 150 720 200 720 200 703 c 200 686 150 686 150 703 c S ";
    assert_eq!(kinds(&page_of(&c)), [long]);
    // Not drawings: page border, divider, underline, shaded rows, a rounded box around text, a white background.
    let mut c = "20 20 572 752 re S 72 720 m 540 720 l S 72 697 m 120 697 l S 1 g 72 300 200 200 re f 0.9 g ".to_string();
    c += "72 640 300 14 re f 72 612 300 14 re f 72 584 300 14 re f ";
    c += "80 500 m 300 500 l 305 500 310 505 310 510 c 310 540 l 310 545 305 550 300 550 c 80 550 l 75 550 70 545 70 540 c 70 510 l 70 505 75 500 80 500 c f 0 g ";
    for (y, s) in [(700, "Heading"), (643, "Row one"), (615, "Row two"), (587, "Row three"), (520, "A note in a box")] {
        c += &say(80, y, s);
    }
    assert_eq!(kinds(&page_of(&c)), ["LINE", "Heading", "Row one", "Row two", "Row three", "A note in a box"]);
}

#[test]
fn tables_without_lines() {
    use crate::word::Block;
    let say = |x: i32, y: i32, s: &str| format!("BT /F1 10 Tf {x} {y} Td ({s}) Tj ET ");
    let long = "This is a full line of running text that goes across the page above the table here";
    let lay = |xs: &[i32], top: i32, step: i32, rows: &[&[&str]]| -> String {
        let row = |(y, r): (usize, &&[&str])| r.iter().zip(xs).filter(|c| !c.0.is_empty()).map(|(s, x)| say(*x, top - y as i32 * step, s)).collect::<String>();
        rows.iter().enumerate().map(row).collect()
    };
    let cells = |c: &str| -> Vec<Vec<String>> {
        let b = page_of(c);
        let Some(Block::Table(t)) = laid(&b).into_iter().find(|b| matches!(b, Block::Table(_))) else { return vec![] };
        assert!(t.lines.is_none());
        let mut out = vec![vec![]; t.rows.len()];
        for c in t.cells {
            let s: Vec<_> = c.blocks.iter().map(said).collect();
            out[c.at[0]].push(s.join("|"));
        }
        out
    };
    // A plain table between two paragraphs, with an empty cell.
    let plain = lay(&[80, 200, 300], 650, 16, &[&["Item", "Count", "Price"], &["Paint", "2", "12.50"], &["Brush", "", "4.00"], &["Tape", "10", "3.25"]]);
    let c = say(72, 700, long) + &plain + &say(72, 560, long);
    assert_eq!(kinds(&page_of(&c)), [long, "TABLE", long]);
    assert_eq!(cells(&c), [vec!["Item", "Count", "Price"], vec!["Paint", "2", "12.50"], vec!["Brush", "", "4.00"], vec!["Tape", "10", "3.25"]]);
    // A heading over two columns, and a cell on two lines.
    let mut c = say(215, 650, "Sales in both years") + &say(80, 650, "Region");
    c += &lay(&[80, 200, 300], 632, 18, &[&["Name", "2024", "2025"], &["North", "Up a lot in", "7"]]);
    c += &(say(200, 603, "the spring") + &lay(&[80, 200, 300], 585, 18, &[&["South", "Down", "3"], &["West", "Flat", "5"]]));
    assert_eq!(
        cells(&c),
        [vec!["Region", "Sales in both years"], vec!["Name", "2024", "2025"], vec!["North", "Up a lot in the spring", "7"], vec!["South", "Down", "3"], vec!["West", "Flat", "5"]]
    );
    // Not tables: an article in two columns, a numbered list, plain lines.
    let left = ["The first column of this story", "goes on for a number of lines", "before the reader moves up to", "the top of the second column"];
    let c: String = [72, 320].iter().flat_map(|x| left.iter().enumerate().map(|(i, s)| say(*x, 650 - i as i32 * 12, s)).collect::<Vec<_>>()).collect();
    assert!(!kinds(&page_of(&c)).contains(&"TABLE".to_string()));
    let c = lay(&[72, 100], 650, 14, &[&["1.", "Open the box"], &["2.", "Take out the parts"], &["3.", "Read the notes"], &["4.", "Start"]]);
    assert!(!kinds(&page_of(&c)).contains(&"TABLE".to_string()));
    let c = lay(&[72], 650, 14, &[&["One line"], &["Another line"], &["A third line"]]);
    assert!(!kinds(&page_of(&c)).contains(&"TABLE".to_string()));
}

/// Pages with these contents and a few fonts: F1 plain, F2 bold, F3 italic with serifs, F4 for code.
fn pages_of(all: &[String]) -> Arc<Vec<u8>> {
    let mut d = edit::load(&sample(&vec!["x"; all.len()])).unwrap();
    let mut fonts = dictionary! {};
    for (i, n) in ["Helvetica", "Helvetica-Bold", "Times-Italic", "Courier"].iter().enumerate() {
        let f = d.add_object(dictionary! { "Type" => "Font", "Subtype" => "Type1", "BaseFont" => *n, "Encoding" => "WinAnsiEncoding" });
        fonts.set(format!("F{}", i + 1), f);
    }
    let fonts = d.add_object(fonts);
    for (n, id) in d.get_pages() {
        let c = d.add_object(Stream::new(dictionary! {}, all[n as usize - 1].as_bytes().to_vec()));
        let p = d.get_object_mut(id).unwrap().as_dict_mut().unwrap();
        p.set("Contents", c);
        p.set("Resources", dictionary! { "Font" => fonts });
    }
    Arc::new(edit::save(&mut d).unwrap())
}

/// The text of the paragraphs in one file of a Word document, each with its marks.
fn paragraphs(x: &str, name: &str) -> Vec<(String, String)> {
    let part = x.split("\n[").find(|p| p.starts_with(name)).unwrap_or_default();
    let of = |p: &str| p.split("<w:t").skip(1).filter_map(|t| t.split_once('>')?.1.split_once("</w:t>")).map(|t| t.0).collect::<String>();
    part.split("<w:p>").skip(1).map(|p| (of(p), p.to_string())).filter(|p| !p.0.is_empty()).collect()
}

#[test]
fn word_keeps_columns_lists_and_styles() {
    let say = |f: &str, size: i32, x: i32, y: i32, s: &str| format!("BT /{f} {size} Tf {x} {y} Td ({s}) Tj ET ");
    // A heading, an article in two columns, and a list.
    let story = ["The quick brown fox jumps over the lazy", "dogs that sleep near the old river, and", "then it runs back to the hills where the", "others wait for it until the evening."];
    let mut c = say("F2", 18, 200, 720, "A story in two columns");
    for (k, x) in [72, 320].iter().enumerate() {
        for i in 0..12 {
            c += &say("F1", 11, *x, 690 - i * 13, if i % 4 == 0 && k == 1 { "In the second part, the quick brown fox" } else { story[i as usize % 4] });
        }
    }
    let list = ["Milk and bread", "Six eggs", "A bag of flour"];
    c += &say("F1", 11, 72, 520, "Below the two columns this line runs across the whole page, as a line of a letter does.");
    c += &list.iter().enumerate().map(|(i, s)| say("F1", 11, 90, 500 - i as i32 * 16, "\\225") + &say("F1", 11, 104, 500 - i as i32 * 16, s)).collect::<String>();
    // Styles inside a line, accents, and code.
    c += "BT /F1 11 Tf 72 430 Td (Plain, ) Tj /F2 11 Tf (bold, ) Tj /F3 11 Tf (slanted) Tj /F1 11 Tf 0.8 0 0 rg ( and red words, caf\\351 na\\357ve.) Tj 0 g ET ";
    c += &(say("F4", 10, 72, 400, "let x = 1;") + &say("F4", 10, 84, 388, "print\\(x\\);"));
    let b = pages_of(&[c]);
    let v = kinds(&b);
    assert_eq!(v[0], "A story in two columns");
    let (l, r) = v[1].split_once(" || ").unwrap_or_else(|| panic!("{v:?}"));
    assert!(l.starts_with(&story.join(" ")) && r.starts_with("In the second part") && !l.contains("second"), "{l}\n{r}");
    let x = inside_zip(&to_word(&b, &[0]).unwrap());
    let p = paragraphs(&x, "word/document.xml");
    let find = |s: &str| p.iter().find(|p| p.0.contains(s)).unwrap_or_else(|| panic!("no {s} in {:?}", p.iter().map(|p| &p.0).collect::<Vec<_>>()));
    assert!(x.contains("w:cols w:num=\"2\"") && find("A story in").1.contains("<w:outlineLvl w:val=\"0\"/>"));
    for s in list {
        assert!(find(s).0 == s && find(s).1.contains("<w:numPr>"), "{}", find(s).1);
    }
    let (t, line) = find("Plain, ");
    assert_eq!(t, "Plain, bold, slanted and red words, café naïve.");
    let run = |s: &str| line.split("<w:r>").find(|r| r.contains(s)).unwrap();
    assert!(run("bold").contains("<w:b/>") && !run("Plain").contains("<w:b/>"));
    assert!(run("slanted").contains("<w:i/>") && !run("red").contains("<w:i/>"));
    assert!(run("red").contains("w:color w:val=\"CC0000\"") && !run("Plain").contains("CC0000"));
    // Lines of code stay apart.
    assert_eq!((find("let x").0.as_str(), find("print").0.as_str()), ("let x = 1;", "print(x);"));
}

#[test]
fn word_gets_headers_and_page_numbers() {
    let say = |x: i32, y: i32, s: &str| format!("BT /F1 11 Tf {x} {y} Td ({s}) Tj ET ");
    let long = "This line of text is about as wide as the page, so that it looks like a book.";
    let page = |top: &str, foot: &str, i: usize| {
        let body: String = (0..20).map(|k| say(72, 680 - k * 14, long)).collect();
        say(72, 750, top) + &say(300, 40, foot) + &body + &say(72, 380, &format!("Only on page {i}"))
    };
    let foot = |x: &str| paragraphs(x, "word/footer").into_iter().chain((1..9).flat_map(|n| paragraphs(x, &format!("word/footer{n}.xml")))).map(|p| p.1).collect::<String>();
    // Every page has a header and a number.
    let b = pages_of(&(1..=6).map(|i| page("A small book", &format!("Page {i}"), i)).collect::<Vec<_>>());
    let x = inside_zip(&to_word(&b, &[0, 1, 2, 3, 4, 5]).unwrap());
    let body: String = paragraphs(&x, "word/document.xml").iter().map(|p| p.0.clone() + "\n").collect();
    assert!(!body.contains("small book") && !body.contains("Page ") && (1..=6).all(|i| body.contains(&format!("Only on page {i}"))), "{body}");
    assert_eq!(x.matches("A small book").count(), 1);
    assert!(foot(&x).contains("PAGE") && x.contains("<w:pgNumType w:start=\"1\"/>"));
    // Two pages before the first chapter have numbers of their own kind.
    let v: Vec<String> = (0..8).map(|i| page("A small book", &if i < 2 { ["i", "ii"][i].into() } else { (i - 1).to_string() }, i)).collect();
    let x = inside_zip(&to_word(&pages_of(&v), &(0..8).collect::<Vec<_>>()).unwrap());
    let p = paragraphs(&x, "word/document.xml");
    assert!(p.iter().any(|p| p.0 == "ii") && !p.iter().any(|p| p.0.trim() == "3"));
    let doc = x.split("\n[").find(|p| p.starts_with("word/document.xml")).unwrap();
    let parts: Vec<&str> = doc.split("<w:sectPr>").skip(1).collect();
    assert_eq!(parts.len(), 2);
    assert!(parts[0].contains("headerReference") && !parts[0].contains("footerReference") && !parts[0].contains("pgNumType"));
    assert!(parts[1].contains("footerReference") && parts[1].contains("<w:pgNumType w:start=\"1\"/>"), "{}", parts[1]);
    assert!(!x.contains(['\u{1}', '\u{2}']));
}

#[test]
fn word_copes_with_odd_text() {
    // One sign for two letters right after a number.
    let mut d = edit::load(&sample(&["x"])).unwrap();
    let id = d.add_object(Stream::new(dictionary! {}, b"BT /F1 11 Tf 72 700 Td (1.  \\256nd the book) Tj 0 -14 Td (2.  \\257y home) Tj 0 -14 Td (10) Tj 0 -14 Td (\\256) Tj ET".to_vec()));
    let page = d.get_pages()[&1];
    d.get_object_mut(page).unwrap().as_dict_mut().unwrap().set("Contents", id);
    let b = Arc::new(edit::save(&mut d).unwrap());
    let all: String = paragraphs(&inside_zip(&to_word(&b, &[0]).unwrap()), "word/document.xml").into_iter().map(|p| p.0 + "\n").collect();
    assert!(all.contains("find the book") && all.contains("fly home"), "{all}");
    // White letters on a dark box stay, and text outside the page goes.
    let c = "0.1 0.2 0.5 rg 60 690 300 24 re f 1 g BT /F1 12 Tf 72 698 Td (White on blue) Tj ET 0 g BT /F1 12 Tf 72 660 Td (Below) Tj ET BT /F1 12 Tf 72 -60 Td (Never seen) Tj ET";
    let x = inside_zip(&to_word(&page_of(c), &[0]).unwrap());
    assert!(x.contains("White on blue") && x.contains("Below") && !x.contains("Never seen"));
    // A word printed across the page is left out, and the page stays text.
    let body: String = (0..12).map(|i| format!("BT /F1 11 Tf 72 {} Td (Line {i} of the letter that says a few plain things.) Tj ET ", 700 - i * 16)).collect();
    let x = inside_zip(&to_word(&page_of(&format!("{body} 0.8 g BT /F1 80 Tf 0.707 0.707 -0.707 0.707 180 250 Tm (DRAFT) Tj ET")), &[0]).unwrap());
    let all = paragraphs(&x, "word/document.xml");
    assert!(all.iter().any(|p| p.0.contains("Line 11 of the letter")) && !x.contains("DRAFT") && !x.contains("<w:drawing>"), "{:?}", all.iter().map(|p| &p.0).collect::<Vec<_>>());
    // Three columns of running text become three columns in Word.
    let col = |x: i32| (0..30).map(|i| format!("BT /F1 9 Tf {x} {} Td (Words that fill a narrow column go on) Tj ET ", 700 - i * 12)).collect::<String>();
    let x = inside_zip(&to_word(&page_of(&format!("{}{}{}", col(50), col(230), col(410))), &[0]).unwrap());
    assert!(x.contains("w:num=\"3\""), "{}", x.split("<w:cols").nth(1).unwrap_or_default().chars().take(200).collect::<String>());
}

/// The number of the page stands on the second line of the footer, which starts on page 2.
#[test]
fn word_footer_numbers_that_start_later() {
    let body = |n: usize| (0..20).map(|i| format!("BT /F1 11 Tf 72 {} Td (Page {n} has line {i} with some words of its own here.) Tj ET ", 700 - i * 18)).collect::<String>();
    let pages: Vec<String> = (1..=5).map(|n| format!("{} BT /F1 9 Tf 72 40 Td (North Trading Company) Tj ET {}", body(n), if n > 1 { format!("BT /F1 9 Tf 500 52 Td (Sheet {n}) Tj ET") } else { String::new() })).collect();
    let x = inside_zip(&to_word(&pages_of(&pages), &[0, 1, 2, 3, 4]).unwrap());
    let footers: String = x.split("\n[").filter(|p| p.starts_with("word/footer")).collect();
    // Either the number is a field in a footer, or the lines stay on their pages. It is never lost or the same everywhere.
    let field = footers.contains("PAGE");
    let kept = (2..=5).all(|n| x.contains(&format!("Sheet {n}")));
    assert!(field || kept, "{footers}");
    assert!(!(footers.contains("Sheet 2") && !field), "{footers}");
}

fn retype(b: &Arc<Vec<u8>>, page: usize, from: &str, to: &str) -> Result<(Arc<Vec<u8>>, usize), String> {
    let d = edit::load(b).unwrap();
    let l = crate::retype::sheet(&d, b, page)?.lines().into_iter().find(|l| l.text == from).ok_or(format!("no line {from}"))?;
    let tf = engine::page_info(b).unwrap()[page].1;
    let c = crate::retype::Change { text: to, size: l.size, color: l.color, shift: [0.0; 2] };
    crate::retype::change(b, page, tf, &l, &c).map(|r| (Arc::new(r.0), r.1))
}

fn editable(b: &Arc<Vec<u8>>, page: usize) -> Vec<(String, [i32; 2], [u8; 3])> {
    let s = crate::retype::sheet(&edit::load(b).unwrap(), b, page).unwrap();
    s.lines().into_iter().map(|l| (l.text, [l.r[0].round() as i32, l.r[3].round() as i32], l.color)).collect()
}

#[test]
fn change_text_in_the_page() {
    // Lines written in every way: plain, one after another, with gaps, with ' and ", and inside a form.
    let c = "q 1 0 0 rg BT /F1 12 Tf 72 700 Td (Total: ) Tj (100 euro) Tj 0 -20 Td [(Ke) -20 (rned) -300 (words \\(x\\))] TJ 14 TL (Next line) ' 0 0 (Third line) \" ET Q BT /F1 10 Tf 72 500 Td <4c617374> Tj ET";
    let b = page_of(c);
    let red = [255, 0, 0];
    let was = editable(&b, 0);
    assert_eq!(was.iter().map(|l| l.0.as_str()).collect::<Vec<_>>(), ["Total: 100 euro", "Kerned words (x)", "Next line", "Third line", "Last"]);
    assert_eq!(was[0].2, red);
    // A change in the middle of a chain, then to each other line. All others stay in place.
    let mut now = b.clone();
    let steps = [("Total: 100 euro", "Total: 2500 euro net"), ("Kerned words (x)", "Kerned, longer words (y)"), ("Next line", "Next row"), ("Third line", ""), ("Last", "Least")];
    for (from, to) in steps {
        let (n, lost) = retype(&now, 0, from, to).unwrap();
        assert_eq!(lost, 0);
        now = n;
    }
    let mut got = editable(&now, 0);
    got.sort_by_key(|l| l.1[1]);
    assert_eq!(got.iter().map(|l| l.0.as_str()).collect::<Vec<_>>(), ["Total: 2500 euro net", "Kerned, longer words (y)", "Next row", "Least"]);
    for (g, w) in got.iter().zip([0, 1, 2, 4]) {
        assert!((g.1[0] - was[w].1[0]).abs() <= 1 && (g.1[1] - was[w].1[1]).abs() <= 1 && g.2 == was[w].2, "{g:?} {:?}", was[w]);
    }
    // Deleted words are gone from the file, not just from view.
    let all = text(&now, 0);
    assert!(!all.contains("Third") && !all.contains("100"));
    // A red word after the change stays red and keeps its size.
    let b = page_of("BT /F1 12 Tf 72 700 Td (Pay ) Tj 1 0 0 rg (today) Tj ET");
    let (n, _) = retype(&b, 0, "Pay today", "Pay it today").unwrap();
    let g = engine::glyphs(&engine::open(&n).unwrap().pages()[0]);
    let of = |c: &str| g.iter().find(|g| g.s == c).unwrap().color;
    assert_eq!((of("P"), of("i"), of("o"), editable(&n, 0)[0].0.as_str()), ([0; 3], [0; 3], red, "Pay it today"));
    let b = page_of(c);
    // Letters that no font here has are refused, and nothing changes.
    assert!(retype(&b, 0, "Last", "日本").is_err());
}

#[test]
fn change_text_in_a_shared_form() {
    // Two pages draw the same form. Changing it on one page leaves the other alone.
    let mut d = edit::load(&sample(&["one", "two"])).unwrap();
    let pages: Vec<_> = d.get_pages().into_values().collect();
    let parent = d.get_dictionary(pages[0]).unwrap().get(b"Parent").unwrap().as_reference().unwrap();
    let mut res = d.get_dictionary(parent).unwrap().get(b"Resources").unwrap().as_dict().unwrap().clone();
    let form = d.add_object(Stream::new(
        dictionary! { "Type" => "XObject", "Subtype" => "Form", "BBox" => vec![0.into(), 0.into(), 612.into(), 792.into()], "Resources" => res.clone() },
        b"BT /F1 12 Tf 72 100 Td (Shared footer) Tj ET".to_vec(),
    ));
    res.set("XObject", dictionary! { "Foot" => form });
    d.get_dictionary_mut(parent).unwrap().set("Resources", res);
    for p in pages {
        let c = d.add_object(Stream::new(dictionary! {}, b"q /Foot Do Q BT /F1 12 Tf 72 700 Td (Own text) Tj ET".to_vec()));
        d.get_dictionary_mut(p).unwrap().set("Contents", c);
    }
    let b = Arc::new(edit::save(&mut d).unwrap());
    let (n, _) = retype(&b, 0, "Shared footer", "Changed footer").unwrap();
    let names = |p| editable(&n, p).into_iter().map(|l| l.0).collect::<Vec<_>>();
    assert_eq!((names(0), names(1)), (vec!["Own text".to_string(), "Changed footer".into()], vec!["Shared footer".to_string(), "Own text".into()]));
}

#[test]
fn edit_text_from_the_window() {
    let f = file("retype", &["Hello Folio", "second page"]);
    let mut r = Robot::new(f.clone());
    r.press("Edit");
    assert!(r.app.tool == crate::Tool::Edit && r.app.panel == crate::ui::Panel::Edit);
    r.click(r.at(100.0, 88.0));
    assert_eq!(r.app.editing.as_ref().unwrap().text, "Hello Folio");
    r.key(egui::Key::End, Default::default());
    r.frame(vec![Event::Text(" 2".into())]);
    r.key(egui::Key::Enter, Default::default());
    r.settle();
    assert_eq!((text(r.app.bytes.as_ref().unwrap(), 0).trim(), r.app.msg.as_str()), ("Hello Folio 2", ""));
    // Move it down by dragging, then delete it, then take both back.
    r.drag(r.at(100.0, 88.0), r.at(120.0, 188.0));
    let at = editable(r.app.bytes.as_ref().unwrap(), 0)[0].1;
    assert!((at[0] - 92).abs() < 3 && (at[1] - 197).abs() < 4, "{at:?}");
    r.click(r.at(130.0, 188.0));
    r.press("Delete");
    r.settle();
    assert!(editable(r.app.bytes.as_ref().unwrap(), 0).is_empty());
    r.app.step(true);
    r.app.step(true);
    r.settle();
    assert_eq!(editable(r.app.bytes.as_ref().unwrap(), 0)[0].1[0], 72);
    // Escape leaves the line as it was.
    r.click(r.at(100.0, 88.0));
    r.frame(vec![Event::Text("zzz".into())]);
    r.key(egui::Key::Escape, Default::default());
    assert!(r.app.editing.is_none() && r.app.tool == crate::Tool::Edit);
    std::fs::remove_file(f).unwrap();
}

/// Changes a line on every page of FOLIO_IN and reports how it went. The last result goes to FOLIO_OUT.
#[test]
#[ignore]
fn retype_given_file() {
    let Some(i) = std::env::var_os("FOLIO_IN") else { return };
    let b = Arc::new(std::fs::read(i).unwrap());
    let d = edit::load(&b).unwrap();
    let (mut ok, mut bad, mut spare, mut none) = (0, vec![], 0, 0);
    let mut last = b.clone();
    let t = std::time::Instant::now();
    for p in 0..engine::page_info(&b).unwrap().len().min(30) {
        let lines = crate::retype::sheet(&d, &b, p).unwrap().lines();
        none += lines.is_empty() as usize;
        let n = lines.len();
        for l in lines.iter().step_by((n / 4).max(1)) {
            let new = match l.text.rsplit_once(' ') { Some((a, z)) => format!("{a} edited {z}"), None => format!("{} edited", l.text) };
            let tf = engine::page_info(&b).unwrap()[p].1;
            let c = crate::retype::Change { text: &new, size: l.size, color: l.color, shift: [0.0; 2] };
            match crate::retype::change(&b, p, tf, l, &c) {
                Ok((n, s)) => { ok += 1; spare += (s > 0) as usize; if p == 1 { last = Arc::new(n); } }
                Err(e) => bad.push(format!("p{} {:?}: {}", p + 1, l.text.chars().take(30).collect::<String>(), e.chars().take(60).collect::<String>())),
            }
        }
    }
    println!("retype ok {ok}, refused {}, stand-in {spare}, pages without text {none}, {:?}", bad.len(), t.elapsed());
    bad.iter().take(6).for_each(|b| println!("  refused {b}"));
    if let Some(o) = std::env::var_os("FOLIO_OUT") { std::fs::write(o, &last[..]).unwrap(); }
}

/// Three pages with nested bookmarks, a named place and links on page 1.
fn linked() -> Vec<u8> {
    let mut d = edit::load(&sample(&["Start", "Middle", "End"])).unwrap();
    let p: Vec<_> = d.get_pages().into_values().collect();
    let [top, a, b, c] = [0; 4].map(|_| d.new_object_id());
    let xyz = |p: lopdf::ObjectId, y: i64| vec![p.into(), "XYZ".into(), 0.into(), y.into(), Object::Null];
    d.objects.insert(top, dictionary! { "First" => a, "Last" => c, "Count" => 2 }.into());
    d.objects.insert(a, dictionary! { "Title" => lopdf::text_string("Café"), "Parent" => top, "Next" => c, "First" => b, "Last" => b, "Count" => -1, "Dest" => xyz(p[0], 792) }.into());
    // A loop back to itself, as in a damaged file.
    d.objects.insert(b, dictionary! { "Title" => Object::string_literal("Part"), "Parent" => a, "Next" => b, "Dest" => Object::string_literal("spot") }.into());
    d.objects.insert(c, dictionary! { "Title" => Object::string_literal("Last page"), "Parent" => top, "A" => dictionary! { "S" => "GoTo", "D" => vec![p[2].into(), "Fit".into()] } }.into());
    let names = dictionary! { "Names" => vec![Object::string_literal("spot"), dictionary! { "D" => xyz(p[1], 392) }.into()] };
    let cat = d.catalog_mut().unwrap();
    cat.set("Outlines", top);
    cat.set("Names", dictionary! { "Dests" => names });
    let link = |y: i64, k: &str, v: Object| -> Object {
        dictionary! { "Type" => "Annot", "Subtype" => "Link", "Rect" => vec![72.into(), y.into(), 200.into(), (y + 20).into()], k => v }.into()
    };
    let act = |s: &str, k: &str, v: &str| -> Object { dictionary! { "S" => s, k => Object::string_literal(v) }.into() };
    let annots = vec![
        link(700, "Dest", Object::string_literal("spot")),
        link(660, "A", act("URI", "URI", "https://example.com/a?b=1")),
        link(620, "A", act("URI", "URI", "file:///C:/Windows/notepad.exe")),
        link(580, "A", act("Launch", "F", "calc.exe")),
    ];
    d.get_dictionary_mut(p[0]).unwrap().set("Annots", annots);
    edit::save(&mut d).unwrap()
}

#[test]
fn links_and_bookmarks_are_read() {
    use crate::links::Target::*;
    let n = crate::links::read(&linked());
    let marks: Vec<_> = n.marks.iter().map(|m| (m.title.as_str(), m.depth, m.folded, m.to.clone().unwrap())).collect();
    assert_eq!(marks, [("Café", 0, true, Page(0, Some([0.0, 792.0]))), ("Part", 1, false, Page(1, Some([0.0, 392.0]))), ("Last page", 0, false, Page(2, None))]);
    let to: Vec<_> = n.links[&0].iter().map(|l| l.to.clone()).collect();
    assert_eq!(to[..2], [Page(1, Some([0.0, 392.0])), Web("https://example.com/a?b=1".into())]);
    assert!(matches!(&to[2..], [Blocked(_), Blocked(_)]));
    // Deleting a page keeps the rest working.
    let mut d = edit::load(&linked()).unwrap();
    edit::delete(&mut d, 1).unwrap();
    let n = crate::links::read(&edit::save(&mut d).unwrap());
    assert_eq!((n.marks[1].to.clone(), n.marks[2].to.clone()), (None, Some(Page(1, None))));
}

#[test]
fn follow_links_in_the_window() {
    let f = std::env::temp_dir().join(format!("folio-test-{}-links.pdf", run()));
    std::fs::write(&f, linked()).unwrap();
    let mut r = Robot::new(f.clone());
    let wait = |r: &mut Robot| for i in 0..600 { r.frame(vec![]); std::thread::sleep(std::time::Duration::from_millis(5)); if i > 40 && r.app.nav_ver == r.app.ver { break; } };
    wait(&mut r);
    assert_eq!(r.app.nav.marks.len(), 3);
    // PDF height 710 is 82 from the top.
    r.click(r.at(100.0, 82.0));
    wait(&mut r);
    assert!(r.app.cur == 1 && (r.app.top - 400.0).abs() < 3.0, "{} {}", r.app.cur, r.app.top);
    r.icon("Back");
    wait(&mut r);
    assert!(r.app.cur == 0 && r.app.top < 1.0);
    r.click(r.at(100.0, 122.0));
    assert_eq!(r.app.msg, "Opened https://example.com/a?b=1");
    r.click(r.at(100.0, 162.0));
    assert!(r.app.msg.starts_with("Folio does not open"), "{}", r.app.msg);
    r.icon("Contents");
    r.press("Last page");
    wait(&mut r);
    assert_eq!(r.app.cur, 2);
    std::fs::remove_file(f).unwrap();
}

/// Counts what is found in FOLIO_IN.
#[test]
#[ignore]
fn links_in_given_file() {
    let Some(i) = std::env::var_os("FOLIO_IN") else { return };
    let b = std::fs::read(i).unwrap();
    let t = std::time::Instant::now();
    let n = crate::links::read(&b);
    let dead = n.marks.iter().filter(|m| m.to.is_none()).count();
    println!("links {} bookmarks {} without target {dead} in {:?}: {:?}", n.links.values().map(Vec::len).sum::<usize>(), n.marks.len(), t.elapsed(), n.marks.iter().take(4).map(|m| &m.title).collect::<Vec<_>>());
}

/// A form as another program might write it: no pictures of the boxes, and one name shared by two boxes.
fn form() -> Vec<u8> {
    let mut d = edit::load(&sample(&["Form"])).unwrap();
    let page = d.get_pages()[&1];
    let [name, notes, tick, plan, pa, pb, land, sig, fixed] = [0; 9].map(|_| d.new_object_id());
    let r = |x: i64, y: i64, w: i64, h: i64| -> Object { vec![x.into(), y.into(), (x + w).into(), (y + h).into()].into() };
    let s = |t: &str| Object::string_literal(t.to_string());
    let w = |t: &str, k: &str, r: Object| dictionary! { "Subtype" => "Widget", "FT" => k, "T" => s(t), "Rect" => r, "F" => 4 };
    let mut put = |id, x: lopdf::Dictionary| _ = d.objects.insert(id, x.into());
    put(name, w("name", "Tx", r(100, 600, 200, 20)));
    let mut n = w("notes", "Tx", r(100, 500, 200, 60));
    n.set("Ff", 1 << 12);
    put(notes, n);
    put(tick, w("agree", "Btn", r(100, 460, 16, 16)));
    put(plan, dictionary! { "FT" => "Btn", "Ff" => 1 << 15, "T" => s("plan"), "Kids" => vec![pa.into(), pb.into()] });
    for (id, x, on) in [(pa, 100, "A"), (pb, 140, "B")] {
        let ap = dictionary! { "N" => dictionary! { on => Object::Null, "Off" => Object::Null } };
        put(id, dictionary! { "Subtype" => "Widget", "Parent" => plan, "Rect" => r(x, 420, 16, 16), "F" => 4, "AS" => "Off", "AP" => ap });
    }
    let mut c = w("land", "Ch", r(100, 380, 200, 20));
    c.set("Ff", 1 << 17);
    c.set("Opt", vec![vec![s("se"), s("Sweden")].into(), vec![s("no"), s("Norway")].into()]);
    put(land, c);
    put(sig, w("sign", "Sig", r(350, 600, 200, 50)));
    let mut f = w("fixed", "Tx", r(100, 250, 200, 20));
    f.set("Ff", 1);
    put(fixed, f);
    let all: Vec<Object> = [name, notes, tick, pa, pb, land, sig, fixed].map(Object::from).to_vec();
    d.get_dictionary_mut(page).unwrap().set("Annots", all);
    let fields: Vec<Object> = [name, notes, tick, plan, land, sig, fixed].map(Object::from).to_vec();
    d.catalog_mut().unwrap().set("AcroForm", dictionary! { "Fields" => fields, "DA" => s("/Helv 0 Tf 0 g"), "XFA" => s("old") });
    edit::save(&mut d).unwrap()
}

/// The share of dark points in an area given in PDF units on a letter page.
fn dark(b: &[u8], r: [f32; 4]) -> f32 {
    let pdf = engine::open(&Arc::new(b.to_vec())).unwrap();
    let (w, _, px) = engine::raster(&pdf.pages()[0], &hayro::RenderCache::new(), 2.0);
    let (mut n, mut all) = (0, 0);
    for y in ((792.0 - r[3]) * 2.0) as usize..((792.0 - r[1]) * 2.0) as usize {
        for x in (r[0] * 2.0) as usize..(r[2] * 2.0) as usize {
            all += 1;
            n += (px[(y * w + x) * 4 + 1] < 110) as usize;
        }
    }
    n as f32 / all as f32
}

#[test]
fn fill_in_a_form() {
    let mut d = edit::load(&form()).unwrap();
    let f = crate::forms::read(&d).remove(&0).unwrap();
    // The read-only box is left out.
    assert_eq!(f.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(), ["name", "notes", "agree", "plan", "plan", "land", "sign"]);
    for (i, v) in [(0, "Zoë Ångström"), (1, "A long note that needs more than one line in this box.\nSecond"), (2, "Yes"), (4, "B"), (5, "no")] {
        crate::forms::fill(&mut d, f[i].id, v).unwrap();
    }
    assert!(crate::forms::fill(&mut d, f[0].id, "日本").is_err());
    let b = edit::save(&mut d).unwrap();
    let d = edit::load(&b).unwrap();
    let g = crate::forms::read(&d).remove(&0).unwrap();
    assert_eq!((g[0].value.as_str(), g[5].value.as_str()), ("Zoë Ångström", "no"));
    assert!(g[1].value.ends_with("Second") && g[2].ticked() && !g[3].ticked() && g[4].ticked());
    for (i, seen) in [(0, true), (1, true), (2, true), (3, false), (4, true), (5, true), (6, false)] {
        assert_eq!(dark(&b, f[i].r) > 0.01, seen, "field {i}: {}", dark(&b, f[i].r));
    }
    assert!(!d.catalog().unwrap().get(b"AcroForm").unwrap().as_dict().unwrap().has(b"XFA"));
    // Untick again.
    let mut d = d;
    crate::forms::fill(&mut d, g[2].id, "Off").unwrap();
    assert!(dark(&edit::save(&mut d).unwrap(), f[2].r) < 0.01);
    // A name for "ticked" in another writing is kept byte for byte.
    let id = g[2].id;
    let look = d.add_object(Stream::new(dictionary! { "Type" => "XObject", "Subtype" => "Form", "BBox" => vec![0.into(), 0.into(), 10.into(), 10.into()] }, vec![]));
    let n = lopdf::Dictionary::from_iter([(b"S\xED".to_vec(), Object::from(look)), (b"Off".to_vec(), look.into())]);
    d.get_dictionary_mut(id).unwrap().set("AP", dictionary! { "N" => n });
    let read = crate::forms::read(&d).remove(&0).unwrap();
    let crate::forms::Kind::Check(on) = &read[2].kind else { panic!() };
    for v in [on.as_str(), "Off", on.as_str()] {
        crate::forms::fill(&mut d, id, v).unwrap();
    }
    let x = d.get_dictionary(id).unwrap();
    assert_eq!(x.get(b"AS").unwrap().as_name().unwrap(), b"S\xED");
    assert!(x.get(b"AP").unwrap().as_dict().unwrap().get(b"N").unwrap().as_dict().unwrap().get(b"S\xED").unwrap().as_reference().is_ok());
}

#[test]
fn fill_and_sign_in_the_window() {
    let f = std::env::temp_dir().join(format!("folio-test-{}-form.pdf", run()));
    std::fs::write(&f, form()).unwrap();
    let mut r = Robot::new(f.clone());
    let wait = |r: &mut Robot| for i in 0..600 { r.frame(vec![]); std::thread::sleep(std::time::Duration::from_millis(5)); if i > 40 && r.app.nav_ver == r.app.ver { break; } };
    let values = |r: &Robot| crate::forms::read(&edit::load(r.app.bytes.as_ref().unwrap()).unwrap()).remove(&0).unwrap().iter().map(|f| f.value.clone()).collect::<Vec<_>>();
    wait(&mut r);
    r.click(r.at(150.0, 182.0));
    r.frame(vec![Event::Text("Ada".into())]);
    // Tab goes on to the notes.
    let tab = |pressed| Event::Key { key: egui::Key::Tab, physical_key: None, pressed, repeat: false, modifiers: Default::default() };
    r.frame(vec![tab(true)]);
    r.frame(vec![tab(false)]);
    wait(&mut r);
    r.frame(vec![Event::Text("Hello".into())]);
    r.click(r.at(108.0, 324.0));
    wait(&mut r);
    r.click(r.at(148.0, 364.0));
    wait(&mut r);
    r.click(r.at(150.0, 402.0));
    r.press("Norway");
    wait(&mut r);
    assert_eq!(values(&r)[..6], ["Ada", "Hello", "Yes", "Off", "B", "no"]);
    // The signature box opens the drawing window.
    r.click(r.at(450.0, 165.0));
    wait(&mut r);
    assert!(r.app.making.is_some());
    r.drag(egui::pos2(450.0, 380.0), egui::pos2(650.0, 420.0));
    r.press("Use signature");
    wait(&mut r);
    let p = r.app.placing.as_ref().unwrap().r;
    assert!(p[0] >= 349.0 && p[2] <= 551.0 && p[1] >= 141.0 && p[3] <= 193.0, "{p:?}");
    r.drag(r.at((p[0] + p[2]) / 2.0, (p[1] + p[3]) / 2.0), r.at((p[0] + p[2]) / 2.0 - 100.0, (p[1] + p[3]) / 2.0 + 100.0));
    let q = r.app.placing.as_ref().unwrap().r;
    assert!((q[0] - p[0] + 100.0).abs() < 8.0 && (q[1] - p[1] - 100.0).abs() < 8.0, "{p:?} {q:?}");
    r.press("Place here");
    wait(&mut r);
    let b = r.app.bytes.clone().unwrap();
    assert!(dark(&b, [q[0], 792.0 - q[3], q[2], 792.0 - q[1]]) > 0.005);
    r.key(egui::Key::Z, egui::Modifiers::COMMAND);
    wait(&mut r);
    assert!(dark(r.app.bytes.as_ref().unwrap(), [q[0], 792.0 - q[3], q[2], 792.0 - q[1]]) < 0.001);
    std::fs::remove_file(f).unwrap();
}

#[test]
fn photographed_signature_loses_its_paper() {
    // Paper that gets darker to the right, with a blue line.
    let img = image::RgbaImage::from_fn(600, 200, |x, y| {
        let p = 235 - (x / 6) as u8;
        if (90..100).contains(&y) && (100..500).contains(&x) { image::Rgba([20, 40, 120, 255]) } else { image::Rgba([p, p, p - 8, 255]) }
    });
    let out = crate::sign::clear_paper(&img).unwrap();
    assert!((398..=404).contains(&out.width()) && (10..=12).contains(&out.height()), "{:?}", out.dimensions());
    let p = out.get_pixel(200, 5);
    assert!(p[3] > 240 && p[2] > p[0] + 60, "{p:?}");
}

/// Fill in every field of FOLIO_IN, and sign it, into FOLIO_OUT.
#[test]
#[ignore]
fn fill_given_file() {
    let (Some(i), Some(o)) = (std::env::var_os("FOLIO_IN"), std::env::var_os("FOLIO_OUT")) else { return };
    let b = std::fs::read(i).unwrap();
    let mut d = edit::load(&b).unwrap();
    let mut all: Vec<_> = crate::forms::read(&d).into_iter().collect();
    all.sort_by_key(|f| f.0);
    for (p, f) in all.into_iter().flat_map(|(p, v)| v.into_iter().map(move |f| (p, f))) {
        use crate::forms::Kind::*;
        let v = match &f.kind {
            Text { lines: true, .. } => "First line of a note that is long enough to wrap\nSecond line".into(),
            Text { max, .. } => "Zoë 12345".chars().take(max.unwrap_or(99)).collect(),
            Check(on) | Radio(on) => on.clone(),
            Choice(o) => o.last().map(|o| o.0.clone()).unwrap_or_default(),
            Sign => { println!("page {p} {} sign", f.name); continue }
        };
        println!("page {p} {} {:?} = {v:?}: {:?}", f.name, f.kind, crate::forms::fill(&mut d, f.id, &v));
    }
    let img = image::RgbaImage::from_fn(200, 80, |x, y| image::Rgba([20, 50, 150, if (x as i32 * 2 / 5 - y as i32).abs() < 4 { 255 } else { 0 }]));
    let b = Arc::new(b);
    let tf = engine::page_info(&b).unwrap()[0].1;
    crate::forms::stamp(&mut d, 0, tf, [300.0, 40.0, 400.0, 80.0], &img).unwrap();
    std::fs::write(o, edit::save(&mut d).unwrap()).unwrap();
}

/// Everything a file holds, unpacked: strings, names and streams, with hexadecimal text decoded.
fn unpacked(b: &[u8]) -> String {
    let d = lopdf::Document::load_mem(b).unwrap();
    let mut out = String::new();
    for o in d.objects.values() {
        out += &format!("{o:?}\n");
        if let Object::Stream(s) = o { out += &String::from_utf8_lossy(&s.get_plain_content().unwrap_or_default()); }
        out.push('\n');
    }
    // Letters written as <41><42> or as numbers.
    let mut more = String::new();
    let mut rest = &out[..];
    while let Some(i) = rest.find('<') {
        let h: String = rest[i + 1..].chars().take_while(|c| c.is_ascii_hexdigit()).collect();
        more.extend(h.as_bytes().chunks_exact(2).map(|p| u8::from_str_radix(std::str::from_utf8(p).unwrap(), 16).unwrap() as char));
        rest = &rest[i + 1..];
    }
    out + "\n" + &more
}

fn redacted(b: &[u8], marks: &[(usize, [f32; 4])]) -> (Vec<u8>, crate::redact::Report) {
    crate::redact::redact(&Arc::new(b.to_vec()), marks).unwrap()
}

/// Commands on a letter page, with extra objects under the names X0, X1 and so on.
fn page_with(c: &str, extra: Vec<Stream>) -> Vec<u8> {
    let mut d = edit::load(&page_of(c)).unwrap();
    let mut x = lopdf::Dictionary::new();
    for (i, s) in extra.into_iter().enumerate() {
        let id = d.add_object(s);
        x.set(format!("X{i}"), id);
    }
    let page = d.get_pages()[&1];
    let mut res = match edit::inherited(&d, page, b"Resources").unwrap() { Object::Reference(r) => d.get_dictionary(r).unwrap().clone(), o => o.as_dict().unwrap().clone() };
    res.set("XObject", x);
    d.get_dictionary_mut(page).unwrap().set("Resources", res);
    edit::save(&mut d).unwrap()
}

#[test]
fn redacted_text_is_gone() {
    // Whole commands, parts of commands, letters placed one by one, and a copy for screen readers.
    let one = "Marlowe".chars().map(|c| format!("({c}) Tj 7.31 0 Td ")).collect::<String>();
    let b = page_of(&format!(
        "BT /F1 12 Tf 72 700 Td (Name: Secretname, then more) Tj 0 -40 Td {one}(after) Tj ET \
         /Span <</ActualText (Secretname)>> BDC BT /F1 12 Tf 72 600 Td (kept line) Tj ET EMC"
    ));
    let r = |a: f32, w: f32, y: f32| (0, [a, 792.0 - y - 10.0, a + w, 792.0 - y + 3.0]);
    let start = 72.0 + engine::width("Name: ") as f32 * 12.0;
    let (out, rep) = redacted(&b, &[r(start - 0.5, engine::width("Secretname") as f32 * 12.0 + 0.5, 700.0), r(71.0, 7.0 * 7.31, 660.0)]);
    assert!(rep.pictures.is_empty() && rep.again.is_empty(), "{rep:?}");
    let t = text(&out, 0);
    assert!(t.contains("Name:") && t.contains(", then more") && t.contains("after") && t.contains("kept line"), "{t}");
    let all = unpacked(&out);
    for s in ["Secret", "Marlowe", "7.31", "ActualText"] { assert!(!all.contains(s), "{s} is still there: {all}"); }
    // The space left is one number, not one for each letter.
    let c = all.lines().find(|l| l.contains("Tj") || l.contains("] TJ")).unwrap();
    assert!(!c.contains("] TJ  [") || c.len() < 1500, "{c}");
    // Black where the text was, and unchanged elsewhere.
    assert!(dark(&out, [start + 2.0, 700.0, start + 50.0, 708.0]) > 0.99);
}

#[test]
fn redacted_pictures_lose_their_pixels() {
    // Left half red, right half blue.
    let (w, h) = (80usize, 40usize);
    let img = |f: &dyn Fn(usize, usize) -> [u8; 3]| Stream::new(
        dictionary! { "Type" => "XObject", "Subtype" => "Image", "Width" => w as i64, "Height" => h as i64, "ColorSpace" => "DeviceRGB", "BitsPerComponent" => 8 },
        (0..h).flat_map(|y| (0..w).map(move |x| (x, y))).flat_map(|(x, y)| f(x, y)).collect(),
    );
    let two = img(&|x, _| if x < 40 { [200, 30, 30] } else { [30, 30, 200] });
    let small = img(&|_, _| [1, 222, 3]);
    let b = page_with("q 160 0 0 80 100 600 cm /X0 Do Q q 20 0 0 20 400 600 cm /X1 Do Q 100 500 m 130 540 170 540 200 500 c f 100 400 50 50 re f", vec![two, small]);
    // The right half of one picture, all of the other, and all of the curve.
    let (out, rep) = redacted(&b, &[(0, [180.0, 100.0, 270.0, 200.0]), (0, [395.0, 160.0, 425.0, 200.0]), (0, [90.0, 240.0, 210.0, 300.0])]);
    assert!(rep.pictures.is_empty(), "{rep:?}");
    let d = edit::load(&out).unwrap();
    let pics: Vec<_> = d.objects.values().filter_map(|o| o.as_stream().ok()).filter(|s| s.dict.get(b"Subtype").and_then(|n| n.as_name()).ok() == Some(b"Image")).collect();
    assert_eq!(pics.len(), 1);
    let px = pics[0].get_plain_content().unwrap();
    assert_eq!(px.len(), w * h * 3);
    assert!(px.chunks(3).all(|p| p[2] < 100), "blue is left");
    assert_eq!(&px[..3], [200, 30, 30]);
    let all = unpacked(&out);
    assert!(!all.contains("540") && all.contains("100 400 50 50 re"));
    // A curve that is only partly marked cannot be cut, so the page becomes a picture.
    let (out, rep) = redacted(&b, &[(0, [90.0, 240.0, 150.0, 300.0])]);
    assert_eq!(rep.pictures, [0]);
    assert!(!unpacked(&out).contains("540"));
}

#[test]
fn redaction_covers_copies() {
    // Form values, notes, bookmarks, the title, and a form shared with an unmarked page.
    let mut d = edit::load(&form()).unwrap();
    let f = crate::forms::read(&d).remove(&0).unwrap();
    crate::forms::fill(&mut d, f[0].id, "Topsecret").unwrap();
    let info = d.add_object(dictionary! { "Title" => Object::string_literal("About Hushhush"), "Author" => Object::string_literal("Someone") });
    d.trailer.set("Info", info);
    let page = d.get_pages()[&1];
    let (top, mark) = (d.new_object_id(), d.new_object_id());
    // LaTeX keeps titles in objects of their own.
    let title = d.add_object(Object::string_literal("Hushhush"));
    d.objects.insert(top, dictionary! { "First" => mark, "Last" => mark }.into());
    d.objects.insert(mark, dictionary! { "Title" => title, "Parent" => top, "Dest" => vec![page.into(), "Fit".into()] }.into());
    d.catalog_mut().unwrap().set("Outlines", top);
    let s = d.add_object(Stream::new(dictionary! {}, b"BT /F1 12 Tf 72 700 Td (Hushhush) Tj 0 -650 Td (Hushhush) Tj ET".to_vec()));
    d.get_dictionary_mut(page).unwrap().set("Contents", s);
    let b = edit::save(&mut d).unwrap();
    assert!(unpacked(&b).contains("Topsecret"));
    let (out, rep) = redacted(&b, &[(0, [90.0, 170.0, 310.0, 195.0]), (0, [70.0, 78.0, 130.0, 96.0])]);
    assert!(rep.pictures.is_empty(), "{rep:?}");
    assert_eq!((rep.notes, &rep.again[..]), (1, &[0usize][..]));
    let all = unpacked(&out);
    assert!(!all.contains("Topsecret") && !all.contains("About") && all.contains("Someone") && all.contains("Redacted"));
    assert_eq!(crate::forms::read(&edit::load(&out).unwrap())[&0].len(), f.len() - 1);
    // Marking the second copy too leaves nothing.
    let (out, rep) = redacted(&out, &[(0, [70.0, 728.0, 130.0, 746.0])]);
    assert!(rep.again.is_empty() && !unpacked(&out).contains("Hushhush"));
}

#[test]
fn redact_in_the_window() {
    let f = file("redact", &["Public words and a password", "Other line"]);
    let mut r = Robot::new(f.clone());
    r.key(egui::Key::F, egui::Modifiers::COMMAND);
    r.settle();
    r.frame(vec![Event::Text("password".into())]);
    for _ in 0..60 { r.frame(vec![]); std::thread::sleep(std::time::Duration::from_millis(5)); }
    r.app.tool = crate::Tool::Redact;
    r.press("Mark 1 found");
    assert_eq!(r.app.marks.len(), 1);
    // A marked file cannot be saved, as nothing is removed yet.
    assert!(!r.app.save(false) && r.app.msg.contains("Nothing has been removed"));
    r.press("Remove 1");
    for _ in 0..400 { if r.app.redacting.is_none() { break; } r.frame(vec![]); std::thread::sleep(std::time::Duration::from_millis(5)); }
    assert!(r.app.msg.starts_with("Removed for good") && r.app.marks.is_empty() && r.app.redacted, "{}", r.app.msg);
    let b = r.app.bytes.clone().unwrap();
    assert!(!unpacked(&b).contains("password") && text(&b, 0).contains("Public words"));
    // Dragging marks an area, and clicking it takes the mark away.
    r.drag(r.at(60.0, 60.0), r.at(200.0, 110.0));
    assert_eq!(r.app.marks.len(), 1);
    r.click(r.at(100.0, 90.0));
    assert!(r.app.marks.is_empty());
    std::fs::remove_file(f).unwrap();
}

/// Redact FOLIO_WORDS (separated by |) and boxes FOLIO_BOXES (page,x0,y0,x1,y1;...) in FOLIO_IN into FOLIO_OUT.
#[test]
#[ignore]
fn redact_given_file() {
    let (Some(i), Some(o)) = (std::env::var_os("FOLIO_IN"), std::env::var_os("FOLIO_OUT")) else { return };
    let b = Arc::new(std::fs::read(i).unwrap());
    let mut marks: Vec<(usize, [f32; 4])> = vec![];
    for s in std::env::var("FOLIO_BOXES").unwrap_or_default().split(';').filter(|s| !s.is_empty()) {
        let v: Vec<f32> = s.split(',').map(|v| v.parse().unwrap()).collect();
        marks.push((v[0] as usize, [v[1], v[2], v[3], v[4]]));
    }
    let words = std::env::var("FOLIO_WORDS").unwrap_or_default();
    for (p, page) in engine::open(&b).unwrap().pages().iter().enumerate() {
        let t = engine::text_of(page);
        for w in words.split('|').filter(|w| !w.is_empty()) {
            let w: Vec<String> = w.chars().map(|c| c.to_string()).collect();
            for k in 0..t.len().saturating_sub(w.len()) {
                if (0..w.len()).all(|j| t[k + j].s == w[j]) {
                    let r = t[k..k + w.len()].iter().fold([f32::MAX, f32::MAX, 0.0, 0.0], |a: [f32; 4], c| [a[0].min(c.r[0]), a[1].min(c.r[1]), a[2].max(c.r[2]), a[3].max(c.r[3])]);
                    marks.push((p, r));
                }
            }
        }
    }
    let t = std::time::Instant::now();
    let r = crate::redact::redact(&b, &marks);
    println!("marks {} {:?} in {:?}", marks.len(), r.as_ref().map(|r| &r.1), t.elapsed());
    std::fs::write(o, r.unwrap().0).unwrap();
}

#[test]
fn places_and_updates() {
    use crate::{store, update};
    let dir = std::env::temp_dir().join(format!("folio-test-{}-keep", run()));
    let (a, b) = (PathBuf::from("C:/x/One é.pdf"), PathBuf::from("C:/x/two.pdf"));
    let at = store::Place { page: 4, top: 120.0, zoom: Some(1.5) };
    store::keep(&dir, &a, at);
    store::keep(&dir, &b, store::Place { page: 1, top: 0.0, zoom: None });
    // Windows does not tell capitals apart in file names.
    assert_eq!(store::place(&dir, &PathBuf::from("c:\\X\\one É.PDF")), Some(at));
    assert_eq!(store::place(&dir, &b).unwrap().zoom, None);
    assert_eq!((store::clear(&dir), store::place(&dir, &a)), (2, None));
    store::set_remember(&dir, false);
    assert!(!store::remembers(&dir));
    store::set_remember(&dir, true);
    assert!(store::remembers(&dir));

    assert!(update::newer("0.10.0", "0.9.9") && !update::newer("0.2.0", "0.2.0") && !update::newer("x", "0.1.0"));
    assert_eq!(update::sha(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    // A damaged download changes nothing, a good one takes the place of the old program.
    let exe = dir.join("folio.exe");
    std::fs::write(&exe, b"old").unwrap();
    let new = b"MZ new program";
    let r = update::parse(&format!("9.0.0 {} {}\n", new.len(), update::sha(new))).unwrap();
    let setup = dir.join("setup.exe");
    std::fs::write(&setup, b"MZ new progra!").unwrap();
    assert!(update::unpack(&setup, &r).unwrap_err().contains("damaged"));
    std::fs::remove_file(setup).unwrap();
    assert!(update::replace(&exe, b"<html>").is_err() && std::fs::read(&exe).unwrap() == b"old");
    update::replace(&exe, new).unwrap();
    assert_eq!(std::fs::read(&exe).unwrap(), new);
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
    update::tidy(&exe);
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn reopen_where_it_was_left() {
    let f = file("left", &["One", "Two", "Three", "Four"]);
    let g = file("other", &["Other"]);
    let mut r = Robot::new(f.clone());
    (r.app.goto, r.app.goto_y) = (Some(2), 200.0);
    for _ in 0..40 { r.frame(vec![]); }
    assert_eq!(r.app.cur, 2);
    // Opening another one keeps the place of this one.
    r.app.request_open(vec![g.clone()]);
    for _ in 0..3 { r.frame(vec![]); }
    let mut r = Robot::new(g.clone());
    r.app.request_open(vec![f.clone()]);
    for _ in 0..40 { r.frame(vec![]); }
    assert!(r.app.cur == 2 && (r.app.top - 200.0).abs() < 1.0, "{} {}", r.app.cur, r.app.top);
    // Off: it starts at the first page.
    r.app.remember = false;
    r.key(egui::Key::W, egui::Modifiers::COMMAND);
    r.app.request_open(vec![f.clone()]);
    for _ in 0..40 { r.frame(vec![]); }
    assert_eq!(r.app.cur, 0);
    for p in [f, g] { std::fs::remove_file(p).unwrap(); }
}

/// The Update button against the real release on GitHub. Run it on a copy: an older version replaces its own file.
#[test]
#[ignore]
fn update_from_github() {
    use crate::update;
    let ctx = egui::Context::default();
    let app = Tabs::new(&ctx, vec![]);
    let mut r = Robot { ctx, app, time: 0.0, labels: vec![], tex: Default::default(), shapes: vec![], size: None };
    let done = |r: &mut Robot| {
        for _ in 0..6000 {
            r.frame(vec![]);
            if !matches!(r.app.update, Some(update::State::Asking | update::State::Fetching(_))) { break; }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        r.frame(vec![]);
        println!("{:?}", r.labels.iter().map(|l| &l.0).filter(|l| l.contains("Folio") || l.contains("version")).collect::<Vec<_>>());
    };
    r.frame(vec![]);
    r.icon("Menu");
    r.frame(vec![]);
    r.press("Check for updates…");
    done(&mut r);
    if let Some(update::State::Found(new)) = &r.app.update {
        let new = new.version.clone();
        r.press("Download and install");
        done(&mut r);
        assert!(matches!(&r.app.update, Some(update::State::Installed(v)) if *v == new));
    } else {
        assert!(matches!(r.app.update, Some(update::State::Newest)));
    }
}

/// Every kind of mark is drawn, read back, moved and deleted again.
#[test]
fn annotations_move_and_go() {
    use crate::{Mark, notes, notes::STAMPS};
    let b = Arc::new(sample(&["Hello Folio, this line gets marked"]));
    let info = engine::page_info(&b).unwrap();
    let mut d = edit::load(&b).unwrap();
    let line = [72.0, 72.0, 250.0, 90.0];
    let all = [
        Mark::Underline(vec![line]),
        Mark::Strike(vec![[72.0, 110.0, 250.0, 128.0]]),
        Mark::Note([300.0, 70.0], "Ask (Ana) about é".into()),
        Mark::Stamp([200.0, 200.0], STAMPS[0].into(), "30 Dec 2026".into()),
        Mark::Distance([100.0, 300.0], [300.0, 350.0], "12.3 m".into()),
        Mark::Area(vec![[100.0, 400.0], [300.0, 400.0], [320.0, 500.0], [90.0, 520.0]], "45.6 m²".into()),
        Mark::Pen(vec![[400.0, 400.0], [450.0, 450.0]], 2.0),
        Mark::Text([400.0, 500.0], "typed".into(), 14.0),
    ];
    for m in &all { edit::mark(&mut d, 0, info[0].1, m, [0.8, 0.1, 0.1]).unwrap(); }
    let out = Arc::new(edit::save(&mut d).unwrap());
    if let Ok(p) = std::env::var("FOLIO_SAMPLE") { std::fs::write(p + "-marks.pdf", &out[..]).unwrap(); }
    let read = |b: &[u8]| notes::read(&edit::load(b).unwrap()).remove(&0).unwrap_or_default();
    let n = read(&out);
    assert_eq!(n.iter().map(|n| n.kind.as_str()).collect::<Vec<_>>(), ["Underline", "StrikeOut", "Text", "Stamp", "Line", "Polygon", "Ink", "FreeText"]);
    assert_eq!((n[2].text.as_str(), n[3].text.as_str(), n[5].text.as_str()), ("Ask (Ana) about é", "APPROVED 30 Dec 2026", "45.6 m²"));
    let t = text(&out, 0);
    for s in ["APPROVED", "12.3 m", "45.6 m²", "typed"] { assert!(t.contains(s), "{s}: {t}"); }
    // Moved and made larger: what is drawn follows.
    let ink = |b: &Arc<Vec<u8>>, r: [f32; 4]| dark_or_colored(b, r);
    assert!(ink(&out, [400.0, 400.0, 450.0, 450.0]) > 0.01);
    let mut d = edit::load(&out).unwrap();
    notes::fit(&mut d, 0, 6, info[0].1, [100.0, 600.0, 300.0, 700.0]).unwrap();
    let moved = Arc::new(edit::save(&mut d).unwrap());
    assert!(ink(&moved, [400.0, 400.0, 450.0, 450.0]) == 0.0 && ink(&moved, [100.0, 600.0, 300.0, 700.0]) > 0.005);
    let r = crate::links::on_screen(read(&moved)[6].r, info[0].1);
    assert!((r[0] - 100.0).abs() < 0.1 && (r[3] - 700.0).abs() < 0.1, "{r:?}");
    // Deleted: nothing of it stays in the file.
    let mut d = edit::load(&out).unwrap();
    assert_eq!(notes::typed(&d, 0, 7), Some((14.0, [0.8, 0.1, 0.1])));
    notes::remove(&mut d, 0, 3).unwrap();
    let gone = edit::save(&mut d).unwrap();
    assert_eq!(read(&gone).len(), 7);
    assert!(!unpacked(&gone).contains("APPROVED"));
    let m = notes::Measure { scale: 100.0, unit: notes::UNITS[2] };
    assert_eq!(m.distance([0.0, 0.0], [72.0, 0.0]), "2.54 m");
    assert_eq!(m.area(&[[0.0, 0.0], [72.0, 0.0], [72.0, 72.0], [0.0, 72.0]]), "6.45 m²");
}

/// How much of an area is not white.
fn dark_or_colored(b: &Arc<Vec<u8>>, r: [f32; 4]) -> f32 {
    let pdf = engine::open(b).unwrap();
    let (w, _, px) = engine::raster(&pdf.pages()[0], &hayro::RenderCache::new(), 1.0);
    let (mut n, mut all) = (0, 0);
    for y in r[1] as usize..r[3] as usize {
        for x in r[0] as usize..r[2] as usize {
            all += 1;
            n += px[(y * w + x) * 4..][..3].iter().any(|v| *v < 200) as usize;
        }
    }
    n as f32 / all as f32
}

#[test]
fn choose_move_and_write_notes() {
    use crate::Tool;
    let f = file("notes", &["Hello Folio"]);
    let mut r = Robot::new(f.clone());
    let find = |r: &mut Robot| {
        for _ in 0..200 {
            r.frame(vec![]);
            if r.app.nav_ver == r.app.ver { break; }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        r.app.nav.notes.get(&0).cloned().unwrap_or_default()
    };
    let tf = r.app.pages[0].1;
    let area = |n: &crate::notes::Note| crate::links::on_screen(n.r, tf);
    // A box, chosen by a click, moved, made larger, and deleted.
    r.key(egui::Key::R, Default::default());
    r.drag(r.at(100.0, 200.0), r.at(200.0, 260.0));
    r.key(egui::Key::V, Default::default());
    find(&mut r);
    r.click(r.at(150.0, 230.0));
    assert_eq!(r.app.chosen, Some((0, 0)));
    r.drag(r.at(150.0, 230.0), r.at(200.0, 330.0));
    let n = find(&mut r);
    let a = area(&n[0]);
    assert!((a[0] - 148.5).abs() < 2.0 && (a[1] - 298.5).abs() < 2.0, "{a:?}");
    assert_eq!(r.app.chosen, Some((0, 0)));
    r.drag(r.at(a[2], a[3]), r.at(a[2] + 50.0, a[3] + 40.0));
    let n = find(&mut r);
    let b = area(&n[0]);
    assert!((b[2] - a[2] - 50.0).abs() < 2.0 && (b[0] - a[0]).abs() < 0.5, "{b:?}");
    r.key(egui::Key::Delete, Default::default());
    assert!(find(&mut r).is_empty() && r.annots() == 0);
    // A sticky note, then other words for it.
    r.key(egui::Key::N, Default::default());
    r.click(r.at(300.0, 300.0));
    r.frame(vec![Event::Text("first".into())]);
    r.press("Done");
    assert_eq!(find(&mut r)[0].text, "first");
    r.app.use_tool(Tool::Select);
    r.click(r.at(310.0, 310.0));
    assert!(r.app.noting.is_some());
    r.frame(vec![]);
    r.key(egui::Key::End, Default::default());
    r.frame(vec![Event::Text(" words".into())]);
    r.press("Done");
    assert_eq!(find(&mut r)[0].text, "first words");
    r.app.chosen = Some((0, 0));
    r.app.delete_note();
    find(&mut r);
    // Typed text can be changed later, and stays one annotation.
    r.key(egui::Key::T, Default::default());
    r.click(r.at(100.0, 400.0));
    r.frame(vec![Event::Text("old".into())]);
    r.click(r.at(450.0, 450.0));
    r.app.use_tool(Tool::Select);
    assert_eq!(find(&mut r)[0].text, "old");
    r.click(r.at(108.0, 408.0));
    r.press("Edit text");
    assert!(r.app.typing.is_some() && r.app.retyping.is_some());
    r.frame(vec![]);
    r.key(egui::Key::End, Default::default());
    r.frame(vec![Event::Text("er".into())]);
    r.click(r.at(450.0, 450.0));
    let n = find(&mut r);
    assert_eq!((n.len(), n[0].text.as_str()), (1, "older"), "{}", r.app.msg);
    // Underline a word, measure, and stamp.
    r.app.use_tool(Tool::Underline);
    r.drag(r.at(73.0, 86.0), r.at(124.0, 86.0));
    r.app.use_tool(Tool::Distance);
    r.drag(r.at(100.0, 500.0), r.at(172.0, 500.0));
    r.app.use_tool(Tool::Area);
    for (x, y) in [(400.0, 300.0), (472.0, 300.0), (472.0, 372.0), (400.0, 300.0)] { r.click(r.at(x, y)); }
    r.app.use_tool(Tool::Stamp);
    r.click(r.at(300.0, 200.0));
    let n = find(&mut r);
    assert_eq!(n[1].kind, "Underline");
    assert!(n[2].text.starts_with("25.4") && n[3].text.ends_with("mm²"), "{n:?}");
    assert!(n[4].text.starts_with("APPROVED"));
    std::fs::remove_file(f).unwrap();
}

#[test]
fn bookmarks_change() {
    use crate::outline::{self, Change::*};
    let look = |b: &[u8]| crate::links::read(b).marks.iter().map(|m| format!("{}{}{}", ">".repeat(m.depth), m.title, if m.folded { "+" } else { "" })).collect::<Vec<_>>().join(" ");
    let run = |b: &[u8], f: &dyn Fn(&mut Document, &[outline::Item]) -> Option<usize>| {
        let mut d = edit::load(b).unwrap();
        let v = outline::flat(&d);
        let at = f(&mut d, &v);
        (edit::save(&mut d).unwrap(), at)
    };
    // A PDF without bookmarks gets its first ones.
    let mut b = sample(&["one", "two", "three"]);
    for (i, t) in ["A", "B", "C", "Dé ✓"].iter().enumerate() {
        b = run(&b, &|d, v| Some(outline::add(d, v, i.checked_sub(1), t, i.min(2), 500.0).unwrap())).0;
    }
    assert_eq!(look(&b), "A B C Dé ✓");
    assert_eq!(crate::links::read(&b).marks[1].to, Some(crate::links::Target::Page(1, Some([0.0, 500.0]))));
    let go = |b: &[u8], i, c| run(b, &|d, v| outline::change(d, v, i, c).unwrap());
    let (b, at) = go(&b, 1, In);
    assert_eq!((look(&b).as_str(), at), ("A >B C Dé ✓", Some(1)));
    let (b, _) = go(&b, 2, In);
    let (b, _) = go(&b, 2, In);
    assert_eq!(look(&b), "A >B >>C Dé ✓");
    // Not possible, so nothing happens.
    assert_eq!(look(&go(&b, 0, Up).0), look(&b));
    let (c, at) = go(&b, 3, Up);
    assert_eq!((look(&c).as_str(), at), ("Dé ✓ A >B >>C", Some(0)));
    let (c, at) = go(&c, 0, Down);
    assert_eq!((look(&c), at), (look(&b), Some(3)));
    assert_eq!(look(&go(&b, 1, Out).0), "A B >C Dé ✓");
    // Folding is kept, and counts are those of the PDF rules.
    let (f, _) = run(&b, &|d, v| { let mut v = v.to_vec(); v[0].folded = true; outline::change(d, &v, 3, Up).unwrap() });
    assert_eq!(look(&f), "Dé ✓ A+ >B >>C");
    let d = edit::load(&f).unwrap();
    let count = |id| d.get_dictionary(id).unwrap().get(b"Count").unwrap().as_i64().unwrap();
    let root = d.catalog().unwrap().get(b"Outlines").unwrap().as_reference().unwrap();
    assert_eq!((count(root), count(outline::flat(&d)[1].id)), (2, -2));
    let (c, _) = go(&b, 1, Delete);
    assert_eq!(look(&c), "A Dé ✓");
    assert_eq!(look(&go(&go(&c, 0, Delete).0, 0, Delete).0), "");
    // The other details of old bookmarks stay.
    let b = linked();
    let (c, _) = go(&b, 2, Up);
    assert_eq!(look(&c), "Last page Café+ >Part");
    assert_eq!(crate::links::read(&c).marks[1].to, crate::links::read(&b).marks[0].to);
}

#[test]
fn bookmarks_in_the_window() {
    let f = file("marks", &["Hello Folio", "second page"]);
    let mut r = Robot::new(f.clone());
    let wait = |r: &mut Robot| for i in 0..600 { r.frame(vec![]); std::thread::sleep(std::time::Duration::from_millis(5)); if i > 10 && r.app.nav_ver == r.app.ver { break; } };
    let names = |r: &Robot| r.app.nav.marks.iter().map(|m| m.title.clone()).collect::<Vec<_>>();
    wait(&mut r);
    // Named after the marked words.
    r.drag(r.at(73.0, 86.0), r.at(124.0, 86.0));
    r.key(egui::Key::B, egui::Modifiers::COMMAND);
    r.frame(vec![]);
    r.key(egui::Key::Enter, Default::default());
    wait(&mut r);
    assert_eq!(names(&r), ["Hello"]);
    // The second one gets a typed name.
    r.app.sel = None;
    r.icon("Add bookmark");
    r.frame(vec![Event::Text("Next".into())]);
    r.key(egui::Key::Enter, Default::default());
    wait(&mut r);
    assert_eq!((names(&r), r.app.bookmark), (vec!["Hello".to_string(), "Next".into()], Some(1)));
    r.icon("One level in");
    wait(&mut r);
    assert_eq!(r.app.nav.marks[1].depth, 1);
    r.icon("Rename bookmark");
    r.frame(vec![Event::Text("Other".into())]);
    r.key(egui::Key::Enter, Default::default());
    wait(&mut r);
    assert_eq!(names(&r), ["Hello", "Other"]);
    r.press("Hello");
    r.icon("Delete bookmark");
    wait(&mut r);
    assert!(names(&r).is_empty() && r.app.nav_ver == r.app.ver);
    r.key(egui::Key::Z, egui::Modifiers::COMMAND);
    wait(&mut r);
    assert_eq!(names(&r).len(), 2);
    std::fs::remove_file(f).unwrap();
}

#[test]
fn passwords() {
    use crate::protect::{self, Failed};
    use lopdf::{EncryptionState, EncryptionVersion, Permissions};
    let plain = linked();
    let said = |b: &[u8], p: &str| match protect::open(b, p) { Ok(Some((b, l))) => (text(&b, 0), l.owner), Ok(None) => ("not protected".into(), false), Err(Failed::Password) => ("password".into(), false), Err(Failed::Other) => ("other".into(), false) };
    let words = text(&plain, 0);
    assert_eq!(said(&plain, "").0, "not protected");
    // Needed for opening.
    let l = protect::new("sésame 1", true, Permissions::all()).unwrap();
    let b = protect::seal(&plain, &l).unwrap();
    assert!(!String::from_utf8_lossy(&b).contains("Last page") && !String::from_utf8_lossy(&b).contains("example.com"));
    assert_eq!((said(&b, "").0.as_str(), said(&b, "wrong").0.as_str()), ("password", "password"));
    assert_eq!(said(&b, "sésame 1"), (words.clone(), true));
    let (open, l) = protect::open(&b, "sésame 1").ok().unwrap().unwrap();
    let n = crate::links::read(&open);
    assert_eq!((n.marks.len(), n.marks[0].title.as_str(), n.links[&0].len()), (3, "Café", 4));
    // Saved again with the same password.
    let again = protect::seal(&open, &l).unwrap();
    assert_eq!((said(&again, "").0.as_str(), said(&again, "sésame 1")), ("password", (words.clone(), true)));
    // Needed only for changes.
    let l = protect::new("boss", false, Permissions::PRINTABLE).unwrap();
    let b = protect::seal(&plain, &l).unwrap();
    assert_eq!((said(&b, ""), said(&b, "boss")), ((words.clone(), false), (words.clone(), true)));
    let l = protect::open(&b, "").ok().unwrap().unwrap().1;
    assert!(l.allowed.contains(Permissions::PRINTABLE) && !l.allowed.intersects(Permissions::COPYABLE | Permissions::MODIFIABLE));
    if let Ok(p) = std::env::var("FOLIO_SAMPLE") { std::fs::write(p + "-owner.pdf", &b).unwrap(); }
    // The older kinds are opened, and kept as they are when saving.
    for v in 0..3 {
        let mut d = edit::load(&plain).unwrap();
        d.trailer.set("ID", vec![Object::string_literal("0123456789abcdef"), Object::string_literal("0123456789abcdef")]);
        let (owner_password, user_password, permissions) = ("own", "use", Permissions::PRINTABLE);
        let filter: Arc<dyn lopdf::encryption::crypt_filters::CryptFilter> = Arc::new(lopdf::encryption::crypt_filters::Aes128CryptFilter);
        let s = EncryptionState::try_from(match v {
            0 => EncryptionVersion::V1 { document: &d, owner_password, user_password, permissions },
            1 => EncryptionVersion::V2 { document: &d, owner_password, user_password, key_length: 128, permissions },
            _ => EncryptionVersion::V4 { document: &d, encrypt_metadata: true, crypt_filters: [(b"StdCF".to_vec(), filter)].into(), stream_filter: b"StdCF".to_vec(), string_filter: b"StdCF".to_vec(), owner_password, user_password, permissions },
        }).unwrap();
        d.encrypt(&s).unwrap();
        let b = edit::save(&mut d).unwrap();
        assert_eq!((said(&b, "").0.as_str(), said(&b, "use"), said(&b, "own")), ("password", (words.clone(), false), (words.clone(), true)), "{v}");
        let (open, l) = protect::open(&b, "own").ok().unwrap().unwrap();
        let mut d = edit::load(&open).unwrap();
        edit::rotate(&mut d, 0, 90).unwrap();
        let b = protect::seal(&edit::save(&mut d).unwrap(), &l).unwrap();
        assert_eq!((said(&b, "").0.as_str(), said(&b, "use").1, said(&b, "own").1), ("password", false, true), "{v}");
        assert_eq!(engine::page_info(&Arc::new(protect::open(&b, "use").ok().unwrap().unwrap().0)).unwrap()[0].0, [792.0, 612.0]);
    }
}

#[test]
fn passwords_in_the_window() {
    let f = file("lock", &["Hello Folio"]);
    let mut r = Robot::new(f.clone());
    // Put one on.
    r.app.show_panel(crate::ui::Panel::All);
    r.press("Protect");
    r.press("Needed only to change it, and everyone can read it");
    r.press("Copying text and pictures");
    if let Some(crate::dialogs::Dialog::Protect(p)) = &mut r.app.dialog { (p.password, p.again) = ("boss".into(), "boss".into()); } else { panic!() }
    for _ in 0..3 { r.frame(vec![]); }
    let at = r.labels.iter().filter(|l| l.0 == "Protect").next_back().unwrap().1;
    r.click(at);
    assert!(r.app.lock.is_some() && r.app.dirty, "{}", r.app.msg);
    r.key(egui::Key::S, egui::Modifiers::COMMAND);
    assert_eq!(r.app.msg, "Saved");
    assert!(edit::load(&std::fs::read(&f).unwrap()).is_ok_and(|d| d.was_encrypted()));
    // Everyone can read it, but not change it.
    let mut r = Robot::new(f.clone());
    r.key(egui::Key::R, Default::default());
    r.drag(r.at(100.0, 200.0), r.at(200.0, 260.0));
    assert!(r.annots() == 0 && r.app.msg.contains("does not allow comments"), "{}", r.app.msg);
    r.app.use_tool(crate::Tool::Select);
    r.app.ask_protect();
    r.frame(vec![]);
    r.frame(vec![Event::Text("no".into())]);
    r.press("Allow changes");
    assert!(r.app.asking.is_some());
    r.frame(vec![]);
    r.frame(vec![Event::Text("boss".into())]);
    r.key(egui::Key::Enter, Default::default());
    assert!(r.app.asking.is_none() && r.app.msg.starts_with("You can change"), "{}", r.app.msg);
    r.key(egui::Key::R, Default::default());
    r.drag(r.at(100.0, 200.0), r.at(200.0, 260.0));
    assert_eq!(r.annots(), 1);
    // Now one for opening.
    r.app.protect(&crate::protect::Protect { password: "in".into(), ..Default::default() });
    r.key(egui::Key::S, egui::Modifiers::COMMAND);
    let ctx = egui::Context::default();
    let mut r = Robot { app: Tabs::new(&ctx, vec![f.clone()]), ctx, time: 0.0, labels: vec![], tex: Default::default(), shapes: vec![], size: None };
    for _ in 0..3 { r.frame(vec![]); }
    assert!(r.app.pages.is_empty() && r.app.asking.is_some());
    r.frame(vec![Event::Text("in".into())]);
    r.press("Open");
    r.settle();
    assert_eq!(r.annots(), 1);
    // And off again.
    r.app.remove_password();
    r.key(egui::Key::S, egui::Modifiers::COMMAND);
    assert!(edit::load(&std::fs::read(&f).unwrap()).is_ok_and(|d| !d.was_encrypted()));
    std::fs::remove_file(f).unwrap();
}

#[test]
fn headers_and_watermarks() {
    use crate::running::{self, Header, Kind as Running, Watermark};
    let mut d = edit::load(&sample(&["Hello Folio", "second", "third"])).unwrap();
    edit::rotate(&mut d, 1, 90).unwrap();
    let b = Arc::new(edit::save(&mut d).unwrap());
    let info = engine::page_info(&b).unwrap();
    let mut h = Header { prefix: "ACME-".into(), bates: 41, first: 5, ..Default::default() };
    (h.text[0], h.text[4], h.text[5]) = ("{file} (é)".into(), "Page {page} of {pages}".into(), "{bates}".into());
    let mut d = edit::load(&b).unwrap();
    running::header(&mut d, &info, &[0, 1], &h, "plan").unwrap();
    let w = Watermark { text: "DRAFT".into(), behind: true, ..Default::default() };
    running::watermark(&mut d, &info, &[0, 1, 2], &w).unwrap();
    let mut img = image::RgbaImage::from_pixel(40, 20, image::Rgba([0, 90, 200, 255]));
    for y in 0..20 { for x in 0..10 { img.put_pixel(x, y, image::Rgba([0, 0, 0, 0])); } }
    let p = Watermark { picture: Some(("logo".into(), Arc::new(img))), angle: 0.0, wide: 50.0, opacity: 100.0, replace: false, ..w.clone() };
    running::watermark(&mut d, &info, &[2], &p).unwrap();
    let out = edit::save(&mut d).unwrap();
    if let Ok(p) = std::env::var("FOLIO_SAMPLE") { std::fs::write(p + "-running.pdf", &out).unwrap(); }
    let t = text(&out, 0);
    for s in ["plan (é)", "Page 5 of 6", "ACME-000041", "DRAFT", "Hello Folio"] { assert!(t.contains(s), "{s}: {t}"); }
    let t = text(&out, 1);
    assert!(t.contains("Page 6 of 6") && t.contains("ACME-000042") && !text(&out, 2).contains("Page"), "{t}");
    // Upright at the bottom of the turned page.
    let out = Arc::new(out);
    let c = chars(&out, 1);
    let a = c.iter().find(|c| c.s == "A" && c.r[1] > 500.0).unwrap();
    assert!((612.0 - a.r[3] - 28.0).abs() < 4.0 && a.r[0] > 650.0, "{:?}", a.r);
    // The picture covers the middle half of the page, and its clear quarter on the left stays clear.
    let mut d = edit::load(&sample(&["one"])).unwrap();
    running::watermark(&mut d, &info, &[0], &p).unwrap();
    let one = Arc::new(edit::save(&mut d).unwrap());
    let ink = |r| dark_or_colored(&one, r);
    assert!(ink([232.0, 323.0, 456.0, 469.0]) > 0.99, "{}", ink([232.0, 323.0, 456.0, 469.0]));
    assert!(ink([140.0, 300.0, 226.0, 490.0]) == 0.0 && ink([462.0, 300.0, 600.0, 490.0]) == 0.0);
    let read = |b: &[u8]| crate::links::read(b).running;
    assert_eq!((read(&b), read(&out)), ([false, false], [true, true]));
    // Added again, it replaces itself.
    let mut d = edit::load(&out).unwrap();
    running::header(&mut d, &info, &[0, 1], &Header { first: 1, ..h.clone() }, "plan").unwrap();
    let t = text(&edit::save(&mut d).unwrap(), 0);
    assert!(t.contains("Page 1 of 2") && !t.contains("Page 5"), "{t}");
    // Taken away, and nothing of it stays in the file.
    assert_eq!(running::remove(&mut d, &[0, 1, 2], Running::Header).unwrap(), 2);
    assert_eq!(running::remove(&mut d, &[0, 1, 2], Running::Watermark).unwrap(), 3);
    let clean = edit::save(&mut d).unwrap();
    assert_eq!((read(&clean), text(&clean, 0).trim(), text(&clean, 1).trim()), ([false, false], "Hello Folio", "second"));
    assert!(!unpacked(&clean).contains("DRAFT") && clean.len() < b.len() + 1500, "{} {}", clean.len(), b.len());
    // Also after the text of the page was changed, which puts all of its content in one piece.
    let l = crate::retype::sheet(&edit::load(&out).unwrap(), &out, 0).unwrap().lines().into_iter().find(|l| l.text.contains("Hello")).unwrap();
    let c = crate::retype::Change { text: "Hello there", size: l.size, color: l.color, shift: [0.0; 2] };
    let (b, _) = crate::retype::change(&out, 0, info[0].1, &l, &c).unwrap();
    assert!(text(&b, 0).contains("DRAFT"));
    let mut d = edit::load(&b).unwrap();
    for k in [Running::Header, Running::Watermark] { running::remove(&mut d, &[0], k).unwrap(); }
    assert_eq!(text(&edit::save(&mut d).unwrap(), 0).trim(), "Hello there");
}

#[test]
fn numbering_in_the_window() {
    let f = file("numbers", &["Hello Folio", "second page"]);
    let mut r = Robot::new(f.clone());
    r.app.show_panel(crate::ui::Panel::All);
    r.press("Numbering");
    r.press("Page numbers");
    r.press("Add");
    r.settle();
    // Only the number, unless the other button is pressed.
    let t = text(r.app.bytes.as_ref().unwrap(), 1);
    assert!(t.lines().any(|l| l.trim() == "2") && !t.contains("Page"), "{t} {}", r.app.msg);
    r.press("Watermark");
    r.press("Add");
    r.settle();
    assert!(text(r.app.bytes.as_ref().unwrap(), 0).contains("CONFIDENTIAL"));
    for _ in 0..200 {
        r.frame(vec![]);
        if r.app.nav_ver == r.app.ver { break; }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    r.press("Watermark");
    r.press("Remove from these pages");
    r.settle();
    let t = text(r.app.bytes.as_ref().unwrap(), 0);
    assert!(!t.contains("CONFIDENTIAL") && t.lines().any(|l| l.trim() == "1") && r.app.dialog.is_none(), "{t}");
    std::fs::remove_file(f).unwrap();
}

#[test]
fn arrow_keys_move_the_pages() {
    use egui::{Key, Modifiers};
    let f = file("arrows", &["First page", "Second page", "Third page"]);
    let mut r = Robot::new(f.clone());
    let rest = |r: &mut Robot| for _ in 0..30 { r.frame(vec![]); };
    rest(&mut r);
    let start = r.app.top;
    for _ in 0..3 { r.key(Key::ArrowDown, Modifiers::NONE); }
    rest(&mut r);
    let moved = (r.app.top - start) * r.app.zoom;
    assert!((moved - 210.0).abs() < 3.0, "{moved}");
    for _ in 0..5 { r.key(Key::ArrowUp, Modifiers::NONE); }
    rest(&mut r);
    assert!((r.app.top - start).abs() < 1.0 && r.app.cur == 0);
    // Left and right turn pages, as long as the page is not wider than the window.
    r.key(Key::ArrowRight, Modifiers::NONE);
    rest(&mut r);
    assert_eq!(r.app.cur, 1);
    r.key(Key::ArrowLeft, Modifiers::NONE);
    rest(&mut r);
    assert_eq!(r.app.cur, 0);
    r.app.set_zoom(4.0);
    rest(&mut r);
    for _ in 0..2 { r.key(Key::ArrowRight, Modifiers::NONE); }
    rest(&mut r);
    assert_eq!(r.app.cur, 0);
    // While typing, the arrow keys belong to the text.
    r.app.fit_to(false);
    rest(&mut r);
    r.key(Key::F, Modifiers::COMMAND);
    rest(&mut r);
    let start = r.app.top;
    r.key(Key::ArrowDown, Modifiers::NONE);
    rest(&mut r);
    assert!((r.app.top - start).abs() < 0.1, "{} {start}", r.app.top);
    std::fs::remove_file(f).unwrap();
}

#[test]
fn booklets_and_posters() {
    use crate::print::{BLANK, By, Layout, Poster};
    assert_eq!(print::booklet(&[0, 1, 2, 3, 4, 5, 6, 7]), [[7, 0], [1, 6], [5, 2], [3, 4]]);
    assert_eq!(print::booklet(&[0, 1, 2, 3, 4]), [[BLANK, 0], [1, BLANK], [BLANK, 2], [3, 4]]);
    assert_eq!(print::booklet(&[9]), [[BLANK, 9], [BLANK, BLANK]]);
    let b = cornered();
    let pdf = engine::open(&b).unwrap();
    let cache = hayro::RenderCache::new();
    let one = Layout::default();
    let paper = print::Paper { w: 600, h: 400, dpi: 72.0, full: (600.0, 400.0), from: (0.0, 0.0) };
    let dark = |px: &[u8], w: usize| {
        let v: Vec<(usize, usize)> = px.chunks(3).enumerate().filter(|c| c.1[0] < 50).map(|c| (c.0 % w, c.0 / w)).collect();
        let (x, y) = (v.iter().map(|p| p.0), v.iter().map(|p| p.1));
        (!v.is_empty()).then(|| [x.clone().min().unwrap(), y.clone().min().unwrap(), x.max().unwrap() + 1, y.max().unwrap() + 1])
    };
    // An empty place on the left leaves the page on the right.
    let l = Layout { cols: 2, swap: false, turn: Turn::Landscape, ..one };
    let r = dark(&print::compose(&pdf, &cache, &[BLANK, 0], &l, &paper), 600).unwrap();
    assert!(r[0] > 300 && r[1] < 20, "{r:?}");
    let f = dark(&print::compose(&pdf, &cache, &[BLANK, 0], &Layout { flip: true, ..l }, &paper), 600).unwrap();
    assert_eq!(f, [600 - r[2], 400 - r[3], 600 - r[0], 400 - r[1]]);
    // 200 by 300 points on 2 by 2 sheets of 200 by 300 points: twice the size, with the square on the first sheet only.
    let paper = print::Paper { w: 200, h: 300, dpi: 72.0, full: (200.0, 300.0), from: (0.0, 0.0) };
    let mut l = Layout { poster: Some(Poster { by: By::Sheets(2, 2), overlap: 0.0, marks: false }), ..one };
    let sides = print::poster(&[0], &[(200.0, 300.0)], &l, (200.0, 300.0));
    assert_eq!(sides, [[0, 0, 2, 2, 0], [0, 1, 2, 2, 0], [0, 2, 2, 2, 0], [0, 3, 2, 2, 0]]);
    let ink: Vec<_> = sides.iter().map(|s| dark(&print::compose(&pdf, &cache, s, &l, &paper), 200)).collect();
    assert_eq!(ink, [Some([0, 0, 80, 80]), None, None, None]);
    // At an exact size, sheets share the overlap: 10 mm is 28 points.
    l.poster = Some(Poster { by: By::Percent(600.0), overlap: 10.0, marks: true });
    let sides = print::poster(&[0], &[(200.0, 300.0)], &l, (200.0, 300.0));
    assert_eq!(sides[0][2..], [7, 7, 0]);
    let at = |i: usize| print::compose(&pdf, &cache, &sides[i], &l, &paper);
    let (a, b) = (at(0), at(1));
    let column = |px: &[u8], x: usize| (30..270).map(|y| px[(y * 200 + x) * 3]).collect::<Vec<_>>();
    // The last strip of one sheet is the first of the next.
    assert_eq!(column(&a, 185), column(&b, 13));
    // Marks are gray and at the same place of the picture.
    assert!(a[(5 * 200 + 185) * 3] == 110 && b[(5 * 200 + 14) * 3] == 110, "{:?}", (180..190).map(|x| a[(5 * 200 + x) * 3]).collect::<Vec<_>>());
    // A wide page needs fewer sheets if they lie on their side.
    let l = Layout { poster: Some(Poster { by: By::Percent(100.0), overlap: 0.0, marks: false }), ..one };
    assert_eq!(l.poster_grid((800.0, 280.0), (200.0, 300.0)), (4, 1, false));
    assert_eq!(l.poster_grid((900.0, 190.0), (200.0, 300.0)), (3, 1, true));
}

#[test]
fn booklet_in_the_dialog() {
    let f = file("booklet", &["one", "two", "three", "four", "five"]);
    let mut r = Robot::new(f.clone());
    r.press("Print");
    let ready = |r: &Robot| if let Some(dialogs::Dialog::Print(p)) = &r.app.dialog { !p.sizes.is_empty() } else { false };
    if ready(&r) {
        r.press("Booklet");
        let Some(dialogs::Dialog::Print(p)) = &r.app.dialog else { panic!() };
        assert!(p.mode == dialogs::Mode::Booklet && p.sides != dialogs::Sides::One && p.effective().per_side() == 2);
        assert!(r.labels.iter().any(|l| l.0 == "5 pages on 2 sheets of paper"), "{:?}", r.labels);
        r.press("Poster");
        assert!(r.labels.iter().any(|l| l.0 == "5 pages on 5 sheets of paper") || r.labels.iter().any(|l| l.0 == "5 pages on 20 sheets of paper"), "{:?}", r.labels);
        r.frame(vec![]);
        assert!(r.labels.iter().any(|l| l.0 == "5 pages on 20 sheets of paper"));
    }
    r.press("Cancel");
    std::fs::remove_file(f).unwrap();
}

/// Two versions with text and drawings.
fn versions() -> (Arc<Vec<u8>>, Arc<Vec<u8>>) {
    let make = |pages: &[(&str, &str)]| {
        let mut d = edit::load(&sample(&pages.iter().map(|p| p.0).collect::<Vec<_>>())).unwrap();
        for (i, id) in edit::pages(&d).into_iter().enumerate() {
            let c = d.add_object(Stream::new(dictionary! {}, pages[i].1.as_bytes().to_vec()));
            let mut all: Vec<Object> = d.get_page_contents(id).into_iter().map(Object::from).collect();
            all.push(c.into());
            d.get_dictionary_mut(id).unwrap().set("Contents", all);
        }
        Arc::new(edit::save(&mut d).unwrap())
    };
    let square = " 0.2 0.4 0.9 rg 100 300 80 80 re f";
    let old = make(&[("The rent is 500 euro each month", ""), ("Signed by both sides today", square), ("Last page", square)]);
    let new = make(&[("The rent is 650 euro each month", ""), ("Signed by both today", square), ("Something new", ""), ("Last page", " 0.2 0.4 0.9 rg 300 300 80 80 re f")]);
    (old, new)
}

#[test]
fn versions_are_compared() {
    use crate::compare::{Kind::*, compare};
    let (old, new) = versions();
    let go = |a, b| compare(a, b, &AtomicUsize::new(0), &AtomicBool::new(false)).unwrap();
    let c = go(&old, &new);
    let got: Vec<_> = c.iter().map(|c| (c.kind, c.page, c.other, c.before.as_str(), c.now.as_str())).collect();
    assert_eq!(got, [(Changed, 0, 0, "500", "650"), (Removed, 1, 1, "sides", ""), (Added, 2, 2, "", "Something new"), (Looks, 3, 2, "", ""), (Looks, 3, 2, "", "")]);
    // The mark is on the changed word, and the squares are where they were drawn.
    let r = c[0].r[0];
    let g = chars(&new, 0);
    let six = g.iter().find(|c| c.s == "6").unwrap().r;
    assert!((r[0] - six[0]).abs() < 0.1 && r[2] - r[0] < 60.0, "{r:?} {six:?}");
    for (i, x) in [(3, 100.0), (4, 300.0)] {
        let r = c[i].r[0];
        assert!((r[0] - x).abs() <= 8.0 && (r[2] - x - 80.0).abs() <= 8.0 && (r[1] - 412.0).abs() <= 8.0, "{r:?}");
    }
    assert!(go(&new, &new).is_empty());
}

#[test]
fn compare_in_the_window() {
    let (old, new) = versions();
    let (f, g) = (file("new", &["x"]), file("old", &["x"]));
    std::fs::write(&f, &new[..]).unwrap();
    std::fs::write(&g, &old[..]).unwrap();
    let mut r = Robot::new(f.clone());
    r.app.compare_with(g.clone());
    for _ in 0..500 {
        r.frame(vec![]);
        if r.app.work.is_none() { break; }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(r.app.msg, "5 differences");
    r.icon("Next difference");
    r.icon("Next difference");
    for _ in 0..20 { r.frame(vec![]); }
    assert_eq!((r.app.compared.as_ref().unwrap().at, r.app.cur), (Some(2), 2));
    assert!(r.labels.iter().any(|l| l.0 == "Something new"));
    std::fs::remove_file(f).unwrap();
    std::fs::remove_file(g).unwrap();
}

/// Certificates are made in memory, and nothing is added to Windows.
#[test]
fn certificate_signatures() {
    use crate::certify::{self, Look, Spot, State};
    let made = certify::create("Ana \"Test\" O'Neil, GmbH", "pass 1").unwrap();
    assert_eq!(certify::from_file(&made, "wrong").err().unwrap(), "This password is not right.");
    assert!(certify::from_file(b"nonsense", "").is_err());
    let id = certify::from_file(&made, "pass 1").unwrap();
    assert_eq!((id.name.as_str(), id.issuer.as_str()), ("Ana \"Test\" O'Neil, GmbH", "Ana \"Test\" O'Neil, GmbH"));
    let look = |page, spot| Look { page, spot, reason: "I agree (fully)".into(), place: "Dhaka".into(), picture: None };
    let read = |b: &[u8]| certify::signed(&edit::load(b).unwrap(), b);
    let mut d = edit::load(&linked()).unwrap();
    edit::rotate(&mut d, 1, 90).unwrap();
    let plain = edit::save(&mut d).unwrap();
    let info = engine::page_info(&Arc::new(plain.clone())).unwrap();
    assert!(read(&plain).is_empty());
    let one = certify::sign(&plain, &info, &id, &look(1, Spot::Corner(true, true))).unwrap();
    let s = read(&one);
    assert_eq!((s.len(), s[0].state, s[0].whole, s[0].trusted), (1, State::Good, true, false));
    assert!(s[0].name.starts_with("Ana") && s[0].reason == "I agree (fully)" && s[0].when.len() == 16, "{s:?}");
    assert!(text(&one, 1).contains("Digitally signed by") && text(&one, 1).contains("I agree (fully)"));
    // The links and bookmarks are still there.
    let n = crate::links::read(&one);
    assert_eq!((n.marks.len(), n.links[&0].len(), n.signed.len()), (3, 4, 1));
    // One letter changed anywhere breaks it.
    let mut bad = one.clone();
    let at = bad.windows(5).position(|w| w == b"Part)" || w == b"/Page").unwrap();
    bad[at + 1] ^= 1;
    assert!(Document::load_mem(&bad).is_err() || read(&bad).iter().all(|s| s.state == State::Broken));
    // A second person signs, and both are valid.
    let other = certify::from_file(&certify::create("Second", "x").unwrap(), "x").unwrap();
    let two = certify::sign(&one, &info, &other, &look(0, Spot::Hidden)).unwrap();
    assert!(two.starts_with(&one));
    let s = read(&two);
    assert_eq!(s.iter().map(|s| (s.state, s.whole)).collect::<Vec<_>>(), [(State::Good, false), (State::Good, true)]);
    assert!(s[0].about(false).1.contains("added to before the next signature") && s[1].about(true).1.starts_with("Unchanged since signing."));
    // Something added later is noticed, and so is a rewritten file.
    let mut more = one.clone();
    more.extend(b"\n% more\n");
    assert_eq!(read(&more).iter().map(|s| (s.state, s.whole)).collect::<Vec<_>>(), [(State::Good, false)]);
    let mut d = edit::load(&one).unwrap();
    edit::rotate(&mut d, 0, 90).unwrap();
    assert_eq!(read(&edit::save(&mut d).unwrap())[0].state, State::Broken);
    // In an empty field of a form.
    let mut d = edit::load(&sample(&["Contract"])).unwrap();
    let page = edit::pages(&d)[0];
    let f = d.add_object(dictionary! { "Type" => "Annot", "Subtype" => "Widget", "FT" => "Sig", "T" => Object::string_literal("Buyer"), "Rect" => vec![100.into(), 100.into(), 300.into(), 160.into()], "P" => page });
    d.get_dictionary_mut(page).unwrap().set("Annots", vec![f.into()]);
    d.catalog_mut().unwrap().set("AcroForm", dictionary! { "Fields" => vec![f.into()] });
    let b = edit::save(&mut d).unwrap();
    let info = engine::page_info(&Arc::new(b.clone())).unwrap();
    let mut pic = image::RgbaImage::new(60, 20);
    for x in 5..55 { pic.put_pixel(x, 10, image::Rgba([10, 30, 160, 255])); }
    let b = certify::sign(&b, &info, &id, &Look { picture: Some(&pic), ..look(0, Spot::Field(0, crate::links::read(&b).fields[&0][0].id)) }).unwrap();
    assert!(read(&b)[0].state == State::Good && crate::links::read(&b).fields.is_empty());
    let d = edit::load(&b).unwrap();
    assert_eq!(d.get_dictionary(edit::pages(&d)[0]).unwrap().get(b"Annots").unwrap().as_array().unwrap().len(), 1);
    if let Ok(p) = std::env::var("FOLIO_SAMPLE") {
        std::fs::write(p.clone() + "-signed.pdf", &two).unwrap();
        std::fs::write(p.clone() + "-field.pdf", &b).unwrap();
        std::fs::write(p + "-id.pfx", &made).unwrap();
    }
}

#[test]
fn sign_in_the_window() {
    use crate::certify::{Certify, State};
    let f = file("sign", &["Hello Folio"]);
    let p = std::env::temp_dir().join(format!("folio-test-{}.pfx", run()));
    std::fs::write(&p, crate::certify::create("Robot", "word").unwrap()).unwrap();
    let mut r = Robot::new(f.clone());
    let wait = |r: &mut Robot| for i in 0..600 { r.frame(vec![]); std::thread::sleep(std::time::Duration::from_millis(5)); if i > 5 && r.app.nav_ver == r.app.ver { break; } };
    wait(&mut r);
    r.app.show_panel(crate::ui::Panel::Sign);
    r.press("Sign with a certificate…");
    // Only the test's own certificate is used, never one of this computer.
    let mut c = Certify { ids: vec![], at: 0, spot: crate::certify::Spot::Corner(true, true), reason: String::new(), place: String::new(), drawn: false, file: Some((p.clone(), "word".into())), new: None, error: String::new() };
    c.add_file();
    assert!(c.error.is_empty() && c.ids.len() == 1, "{}", c.error);
    r.app.dialog = Some(dialogs::Dialog::Certify(Box::new(c)));
    for _ in 0..3 { r.frame(vec![]); }
    let at = r.labels.iter().rev().find(|l| l.0 == "Sign").unwrap().1;
    r.click(at);
    assert!(r.app.msg.starts_with("Signed as Robot"), "{}", r.app.msg);
    wait(&mut r);
    assert!(r.app.nav.signed.len() == 1 && r.app.nav.signed[0].state == State::Good);
    r.key(egui::Key::S, egui::Modifiers::COMMAND);
    let b = std::fs::read(&f).unwrap();
    assert_eq!(crate::links::read(&b).signed[0].state, State::Good);
    // A later change is pointed out.
    r.key(egui::Key::R, Default::default());
    r.drag(r.at(100.0, 200.0), r.at(200.0, 260.0));
    assert!(r.app.msg.contains("makes the signature"), "{}", r.app.msg);
    for f in [f, p] { std::fs::remove_file(f).unwrap(); }
}

/// Ask the window to close, as its cross does. True if it does so.
fn shut(r: &mut Robot) -> bool {
    r.time += 0.05;
    let mut input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1100.0, 800.0))), time: Some(r.time), ..Default::default() };
    input.viewports.entry(egui::ViewportId::ROOT).or_default().events.push(egui::ViewportEvent::Close);
    let app = &mut r.app;
    let out = r.ctx.run_ui(input, |ui| app.draw(ui));
    !out.viewport_output.values().any(|v| v.commands.contains(&egui::ViewportCommand::CancelClose))
}

#[test]
fn tabs_keep_documents_apart() {
    let (f, g, h) = (file("tab-a", &["Alpha", "Two", "Three"]), file("tab-b", &["Beta"]), file("tab-c", &["Gamma"]));
    let mut r = Robot::new(f.clone());
    assert!(r.noted("tab 1").is_none());
    (r.app.goto, r.app.goto_y) = (Some(1), 100.0);
    for _ in 0..30 { r.frame(vec![]); }
    // The second is in front, and the third has not been read yet.
    r.app.request_open(vec![g.clone(), h.clone()]);
    r.settle();
    assert!(r.noted("tab 3").is_some() && r.app.path.as_ref() == Some(&g) && r.app.pages.len() == 1);
    r.key(egui::Key::R, Default::default());
    r.drag(r.at(100.0, 200.0), r.at(200.0, 260.0));
    assert!(r.annots() == 1 && r.app.dirty);
    // Back to the first one, which is where it was left and has nothing to undo.
    let to = |r: &mut Robot, n: usize| { let at = r.noted(&format!("tab {n}")).unwrap(); r.click(at.left_center() + egui::vec2(20.0, 0.0)); for _ in 0..20 { r.frame(vec![]); } };
    to(&mut r, 1);
    assert!(r.app.path.as_ref() == Some(&f) && r.app.undo.is_empty() && !r.app.dirty);
    assert!(r.app.cur == 1 && (r.app.top - 100.0).abs() < 2.0, "{} {}", r.app.cur, r.app.top);
    // Opening a file again goes to its tab.
    r.app.request_open(vec![g.clone()]);
    r.settle();
    assert!(r.app.path.as_ref() == Some(&g) && r.annots() == 1);
    r.key(egui::Key::Tab, egui::Modifiers::COMMAND);
    r.settle();
    assert_eq!(r.app.path.as_ref(), Some(&h));
    // Dragging a tab changes the order, and the same one stays in front.
    let (a, b) = (r.noted("tab 3").unwrap().center(), r.noted("tab 1").unwrap().center());
    r.drag(a, b);
    assert_eq!(r.app.path.as_ref(), Some(&h));
    to(&mut r, 2);
    assert_eq!(r.app.path.as_ref(), Some(&f));
    // Closing one without changes, and an empty tab.
    r.key(egui::Key::W, egui::Modifiers::COMMAND);
    r.settle();
    assert_eq!(r.app.path.as_ref(), Some(&g));
    r.key(egui::Key::T, egui::Modifiers::COMMAND);
    r.frame(vec![]);
    assert!(r.app.bytes.is_none() && r.noted("tab 3").is_some());
    // A file that cannot be opened leaves no tab behind, only a message.
    let bad = file("tab-bad", &["x"]);
    std::fs::write(&bad, b"not a PDF").unwrap();
    to(&mut r, 1);
    r.app.request_open(vec![bad.clone()]);
    for _ in 0..3 { r.frame(vec![]); }
    assert!(r.app.path.as_ref() == Some(&h) && r.app.msg.contains("Could not open"), "{}", r.app.msg);
    // The window asks about the changed one, wherever it is.
    assert!(!shut(&mut r));
    for _ in 0..3 { r.frame(vec![]); }
    assert_eq!(r.app.path.as_ref(), Some(&g));
    r.press("Cancel");
    assert!(!shut(&mut r));
    r.press("Save");
    assert!(shut(&mut r));
    assert_eq!(crate::notes::read(&edit::load(&std::fs::read(&g).unwrap()).unwrap()).len(), 1);
    for p in [f, g, h, bad] { std::fs::remove_file(p).unwrap(); }
}

#[test]
fn closing_a_changed_tab() {
    let (f, g) = (file("close-a", &["Alpha"]), file("close-b", &["Beta"]));
    let mut r = Robot::new(f.clone());
    r.app.request_open(vec![g.clone()]);
    r.settle();
    r.key(egui::Key::R, Default::default());
    r.drag(r.at(100.0, 200.0), r.at(200.0, 260.0));
    r.key(egui::Key::W, egui::Modifiers::COMMAND);
    // Keys do nothing to the document while the question is there.
    r.key(egui::Key::Z, egui::Modifiers::COMMAND);
    assert!(r.app.dirty && r.annots() == 1);
    r.press("Don't save");
    r.settle();
    assert_eq!(r.app.path.as_ref(), Some(&f));
    // The last tab becomes an empty one.
    r.key(egui::Key::W, egui::Modifiers::COMMAND);
    r.frame(vec![]);
    assert!(r.app.bytes.is_none() && shut(&mut r));
    for p in [f, g] { std::fs::remove_file(p).unwrap(); }
}

#[test]
fn handing_files_to_an_open_window() {
    use crate::tabs::call;
    let name = format!(r"\\.\pipe\folio-test-{}", run());
    let files = vec![PathBuf::from(r"C:\a b\Übung 1.pdf"), PathBuf::from(r"C:\two.pdf")];
    assert!(!call::hand_over(&name, &files));
    let first = call::answer(&name, &files).unwrap().unwrap();
    // Nobody else becomes the first window.
    assert!(call::ear(&name, true).is_none());
    let rx = first.listen(|| ());
    // Many at the same moment, as when several files are opened from a folder.
    let all: Vec<_> = (0..12).map(|i| { let n = name.clone(); std::thread::spawn(move || call::answer(&n, &[PathBuf::from(format!(r"C:\{i}.pdf"))]).is_err()) }).collect();
    assert!(all.into_iter().all(|t| t.join().unwrap()));
    let mut got: Vec<_> = (0..12).flat_map(|_| rx.recv_timeout(std::time::Duration::from_secs(2)).unwrap()).collect();
    got.sort();
    got.dedup();
    assert_eq!(got.len(), 12);
    assert!(call::hand_over(&name, &files));
    assert_eq!(rx.recv_timeout(std::time::Duration::from_secs(2)).unwrap(), files);
}

/// Pictures of the newer parts of the window, to look at. Set FOLIO_SAMPLE to where they should go.
#[test]
#[ignore]
fn look_at_the_window() {
    use crate::{dialogs::Dialog, ui::Panel};
    let (old, new) = versions();
    let (f, g) = (file("look-contract", &["x"]), file("look-old", &["x"]));
    std::fs::write(&f, &new[..]).unwrap();
    std::fs::write(&g, &old[..]).unwrap();
    let mut r = Robot::new(f.clone());
    r.app.request_open(vec![g.clone()]);
    r.settle();
    r.key(egui::Key::Tab, egui::Modifiers::COMMAND);
    r.settle();
    r.ctx.set_theme(egui::Theme::Light);
    r.key(egui::Key::ArrowDown, egui::Modifiers::NONE);
    r.picture("read");
    r.icon("Night mode");
    r.settle();
    r.picture("read-night");
    r.icon("Night mode");
    r.settle();
    r.app.show_panel(Panel::Sign);
    r.app.ask_certify();
    if let Some(Dialog::Certify(c)) = &mut r.app.dialog {
        // Names of this computer's own certificates do not belong in a picture.
        c.ids = vec![crate::certify::from_file(&crate::certify::create("Robot", "x").unwrap(), "x").unwrap()];
    }
    r.picture("certify");
    r.press("Make one…");
    r.picture("make");
    r.app.dialog = None;
    r.app.open_header();
    r.picture("header");
    r.press("Bates numbers");
    r.picture("bates");
    r.size = Some(egui::vec2(760.0, 420.0));
    r.picture("low");
    r.size = None;
    r.app.dialog = None;
    r.app.ask_protect();
    r.picture("protect");
    r.app.dialog = None;
    r.app.ask_print();
    r.press("Booklet");
    r.picture("booklet");
    r.press("Poster");
    r.picture("poster");
    r.app.dialog = None;
    r.app.compare_with(g.clone());
    for _ in 0..300 {
        r.frame(vec![]);
        if r.app.work.is_none() { break; }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    r.settle();
    r.picture("compare");
    r.icon("Night mode");
    r.settle();
    for _ in 0..3 { r.icon("Next difference"); }
    for _ in 0..40 { r.frame(vec![]); std::thread::sleep(std::time::Duration::from_millis(5)); }
    r.picture("compare-night");
    for p in [f, g] { std::fs::remove_file(p).unwrap(); }
}

/// Sign real files, given in FOLIO_FILES and separated by semicolons. The signed copies go next to FOLIO_SAMPLE.
#[test]
#[ignore]
fn certify_given_files() {
    use crate::certify::{self, Look, Spot, State};
    let id = certify::from_file(&certify::create("Robot", "x").unwrap(), "x").unwrap();
    for f in std::env::var("FOLIO_FILES").unwrap().split(';') {
        let b = std::fs::read(f).unwrap();
        let info = engine::page_info(&Arc::new(b.clone())).unwrap();
        let t = std::time::Instant::now();
        let look = |s| Look { page: info.len() - 1, spot: s, reason: String::new(), place: String::new(), picture: None };
        let one = certify::sign(&b, &info, &id, &look(Spot::Corner(true, true))).unwrap();
        let two = certify::sign(&one, &info, &id, &look(Spot::Corner(false, true))).unwrap();
        let s = certify::signed(&edit::load(&two).unwrap(), &two);
        assert!(s.len() == 2 && s.iter().all(|s| s.state == State::Good) && s[1].whole, "{f}: {s:?}");
        assert_eq!(engine::page_info(&Arc::new(two.clone())).unwrap().len(), info.len());
        let name = PathBuf::from(f).file_name().unwrap().to_string_lossy().into_owned();
        println!("{name}: {} pages, {} KB, signed twice in {:?}", info.len(), two.len() / 1024, t.elapsed());
        std::fs::write(format!("{}-certified-{name}", std::env::var("FOLIO_SAMPLE").unwrap()), two).unwrap();
    }
}

/// Compare real files: pairs in FOLIO_FILES, all separated by semicolons.
#[test]
#[ignore]
fn compare_given_files() {
    let all: Vec<_> = std::env::var("FOLIO_FILES").unwrap().split(';').map(PathBuf::from).collect();
    for p in all.chunks(2) {
        let t = std::time::Instant::now();
        let [a, b] = [0, 1].map(|i| Arc::new(std::fs::read(&p[i]).unwrap()));
        let c = crate::compare::compare(&a, &b, &AtomicUsize::new(0), &AtomicBool::new(false)).unwrap();
        println!("{:?} and {:?}: {} differences in {:?}", p[0].file_name().unwrap(), p[1].file_name().unwrap(), c.len(), t.elapsed());
        for c in c.iter().take(6) { println!("  {:?} page {} before {:?} now {:?}", c.kind, c.page + 1, c.before.chars().take(60).collect::<String>(), c.now.chars().take(60).collect::<String>()); }
    }
}

/// The text of each file in FOLIO_FILES, written next to it, to compare with other programs.
#[test]
#[ignore]
fn text_of_given_files() {
    for f in std::env::var("FOLIO_FILES").unwrap().split(';') {
        let b = Arc::new(std::fs::read(f).unwrap());
        let n = engine::page_info(&b).unwrap().len();
        std::fs::write(format!("{f}.txt"), (0..n).map(|p| text(&b, p) + "
").collect::<String>()).unwrap();
    }
}

/// Letters narrower than usual, with the small spaces of justified text that some programs write.
#[test]
fn small_spaces_are_seen() {
    let page = |width: i64| {
        let mut d = edit::load(&page_of("BT /F1 10 Tf 50 700 Td [(this) -222 (section)] TJ ET")).unwrap();
        let fonts: Vec<_> = d.objects.iter().filter(|(_, o)| o.as_dict().is_ok_and(|x| x.get(b"BaseFont").is_ok())).map(|(id, _)| *id).collect();
        for id in fonts {
            let f = d.get_dictionary_mut(id).unwrap();
            f.set("FirstChar", 32);
            f.set("LastChar", 126);
            f.set("Widths", vec![Object::from(width); 95]);
        }
        edit::save(&mut d).unwrap()
    };
    assert_eq!(text(&page(390), 0).trim(), "this section");
    assert_eq!(text(&page(600), 0).trim(), "this section");
}

/// Turn real files, given in FOLIO_FILES and separated by semicolons, into Word files and those into PDFs, to look at.
/// They go to the folder FOLIO_SAMPLE. FOLIO_PAGES sets how many pages, and FOLIO_NO_WORD leaves out the PDFs.
#[test]
#[ignore]
fn docx_of_given_files() {
    let out = PathBuf::from(std::env::var("FOLIO_SAMPLE").unwrap());
    for f in std::env::var("FOLIO_FILES").unwrap().split(';') {
        let b = Arc::new(std::fs::read(f).unwrap());
        let n = edit::load(&b).unwrap().get_pages().len().min(std::env::var("FOLIO_PAGES").map_or(5, |n| n.parse().unwrap()));
        let t = std::time::Instant::now();
        let w = match to_word(&b, &(0..n).collect::<Vec<_>>()) {
            Ok(w) => w,
            Err(e) => {
                println!("{f}: {e}");
                continue;
            }
        };
        let p = out.join(format!("{}.docx", std::path::Path::new(f).file_stem().unwrap().to_string_lossy()));
        std::fs::write(&p, &w).unwrap();
        println!("{f}: {n} pages, {:?}", t.elapsed());
        if std::env::var_os("FOLIO_NO_WORD").is_some() { continue; }
        match crate::convert::from_word(&p) {
            Ok(b) => std::fs::write(p.with_extension("pdf"), b).unwrap(),
            Err(e) => println!("  Word: {e}"),
        }
    }
}

/// Try the main work on real files, given in FOLIO_FILES and separated by semicolons, and say what failed.
#[test]
#[ignore]
fn everything_on_given_files() {
    use crate::running::{self, Header, Kind as Running, Watermark};
    use std::panic::{AssertUnwindSafe, catch_unwind};
    let mut bad = 0;
    for f in std::env::var("FOLIO_FILES").unwrap().split(';') {
        let Ok(raw) = std::fs::read(f) else { continue };
        let b = Arc::new(raw);
        let mut step = |name: &str, work: &mut dyn FnMut() -> Result<(), String>| match catch_unwind(AssertUnwindSafe(|| work())) {
            Ok(Ok(())) => {}
            Ok(Err(e)) => println!("{f}: {name}: {e}"),
            Err(_) => {
                bad += 1;
                println!("{f}: {name}: PANIC");
            }
        };
        let Ok(info) = engine::page_info(&b) else {
            println!("{f}: cannot be read");
            continue;
        };
        let n = info.len();
        let some = n.min(4);
        let look = |b: &Arc<Vec<u8>>, p: usize| -> Result<(usize, usize, Vec<u8>), String> {
            let pdf = engine::open(b)?;
            Ok(engine::raster(&pdf.pages()[p], &hayro::RenderCache::new(), 0.4))
        };
        let differ = |a: &(usize, usize, Vec<u8>), b: &(usize, usize, Vec<u8>)| {
            if (a.0, a.1) != (b.0, b.1) { return 1.0; }
            a.2.iter().zip(&b.2).filter(|(x, y)| x.abs_diff(**y) > 40).count() as f32 / a.2.len().max(1) as f32
        };
        let mut first = None;
        step("draw", &mut || { for p in 0..some { let l = look(&b, p)?; if p == 0 { first = Some(l); } } Ok(()) });
        step("text", &mut || { (0..n.min(30)).for_each(|p| _ = text(&b, p)); Ok(()) });
        step("links", &mut || { _ = crate::links::read(&b); Ok(()) });
        step("save", &mut || {
            let mut d = edit::load(&b)?;
            _ = (crate::forms::read(&d), crate::notes::read(&d), crate::outline::flat(&d));
            let s = Arc::new(edit::save(&mut d)?);
            let (new, old) = (look(&s, 0)?, first.clone().ok_or("no picture")?);
            if differ(&new, &old) > 0.002 { return Err(format!("page 1 looks different after saving: {}", differ(&new, &old))); }
            if text(&s, 0) != text(&b, 0) { return Err("page 1 reads differently after saving".into()); }
            Ok(())
        });
        step("pages", &mut || {
            let mut d = edit::load(&b)?;
            edit::rotate(&mut d, 0, 90)?;
            if n > 1 { edit::move_page(&mut d, 0, n - 1)?; edit::delete(&mut d, 0)?; }
            let k = edit::insert(&mut d, 0, &b)?;
            if k != n { return Err(format!("inserted {k} of {n} pages")); }
            let s = Arc::new(edit::save(&mut d)?);
            let now = engine::page_info(&s)?.len();
            if now != n + n - (n > 1) as usize { return Err(format!("{now} pages after inserting")); }
            look(&s, now - 1)?;
            let x = Arc::new(edit::extract(&edit::load(&b)?, &[n - 1])?);
            if engine::page_info(&x)?.len() != 1 { return Err("extract".into()); }
            let (a, z) = (look(&x, 0)?, look(&b, n - 1)?);
            if differ(&a, &z) > 0.002 { return Err(format!("the extracted page looks different: {}", differ(&a, &z))); }
            Ok(())
        });
        step("numbering", &mut || {
            let mut d = edit::load(&b)?;
            let all: Vec<usize> = (0..n).collect();
            let mut h = Header::default();
            h.text[4] = "Page {page} of {pages}".into();
            running::header(&mut d, &info, &all, &h, "file")?;
            running::watermark(&mut d, &info, &all, &Watermark { text: "DRAFT".into(), ..Default::default() })?;
            let s = Arc::new(edit::save(&mut d)?);
            if !text(&s, n - 1).contains(&format!("Page {n} of {n}")) { return Err("the number is not on the last page".into()); }
            look(&s, 0)?;
            let mut d = edit::load(&s)?;
            for k in [Running::Header, Running::Watermark] { running::remove(&mut d, &all, k)?; }
            let s = Arc::new(edit::save(&mut d)?);
            let (new, old) = (look(&s, 0)?, first.clone().ok_or("no picture")?);
            if differ(&new, &old) > 0.002 { return Err(format!("page 1 looks different after removing the numbers: {}", differ(&new, &old))); }
            Ok(())
        });
        step("edit text", &mut || {
            let d = edit::load(&b)?;
            for p in 0..some {
                let lines = crate::retype::sheet(&d, &b, p)?.lines();
                let Some(l) = lines.iter().find(|l| l.text.chars().count() > 3 && l.text.is_ascii()) else { continue };
                let new = format!("{}e", l.text);
                let c = crate::retype::Change { text: &new, size: l.size, color: l.color, shift: [0.0; 2] };
                match crate::retype::change(&b, p, info[p].1, l, &c) {
                    Ok((out, _)) => {
                        let now = crate::retype::sheet(&edit::load(&out)?, &Arc::new(out), p)?.lines();
                        if !now.iter().any(|l| l.text.trim() == new.trim()) { return Err(format!("page {}: the new text {new:?} is not there, but {:?}", p + 1, now.iter().filter(|n| (n.r[1] - l.r[1]).abs() < 4.0).map(|n| (&n.text, n.r)).collect::<Vec<_>>())); }
                        if now.len() != lines.len() { return Err(format!("page {}: {} lines became {}", p + 1, lines.len(), now.len())); }
                    }
                    Err(e) => println!("{f}: edit text refused on page {}: {e}", p + 1),
                }
            }
            Ok(())
        });
        step("redact", &mut || {
            let [w, h] = info[0].0;
            let before = text(&b, 0);
            let (out, r) = crate::redact::redact(&b, &[(0, [w * 0.2, h * 0.3, w * 0.8, h * 0.5])])?;
            let out = Arc::new(out);
            let after = text(&out, 0);
            look(&out, 0)?;
            if after.len() > before.len() { return Err("more text after redaction".into()); }
            if !r.pictures.is_empty() { println!("{f}: redaction made a picture of page 1"); }
            Ok(())
        });
        step("compare", &mut || crate::compare::compare(&b, &b, &AtomicUsize::new(0), &AtomicBool::new(false)).and_then(|c| if c.is_empty() { Ok(()) } else { Err(format!("{} differences with itself", c.len())) }));
        step("protect", &mut || {
            let l = crate::protect::new("pass", true, lopdf::Permissions::all())?;
            let s = crate::protect::seal(&b, &l)?;
            let Ok(Some((open, _))) = crate::protect::open(&s, "pass") else { return Err("does not open again".into()) };
            if text(&open, 0) != text(&b, 0) { return Err("reads differently after a password".into()); }
            Ok(())
        });
    }
    assert_eq!(bad, 0);
}

/// Pictures of the window with the first file of FOLIO_FILES open, to look at. Set FOLIO_SAMPLE to where they should go.
#[test]
#[ignore]
fn tour_of_the_window() {
    use crate::ui::Panel;
    let all: Vec<PathBuf> = std::env::var("FOLIO_FILES").unwrap().split(';').map(PathBuf::from).collect();
    let f = all[0].clone();
    let rest = |r: &mut Robot| for _ in 0..40 { r.frame(vec![]); std::thread::sleep(std::time::Duration::from_millis(5)); };
    // The start page, with the files read last.
    for p in all.iter().rev() { crate::store::keep(&crate::store::folder(), p, crate::store::Place { page: 0, top: 0.0, zoom: None }); }
    let mut r = Robot::new(f.clone());
    r.ctx.set_theme(egui::Theme::Light);
    r.key(egui::Key::T, egui::Modifiers::COMMAND);
    rest(&mut r);
    r.picture("t-welcome");
    let mut r = Robot::new(f);
    r.ctx.set_theme(egui::Theme::Light);
    r.picture("t-start");
    r.icon("Contents");
    r.picture("t-contents");
    r.key(egui::Key::F, egui::Modifiers::COMMAND);
    r.frame(vec![Event::Text("install".into())]);
    r.key(egui::Key::Enter, egui::Modifiers::NONE);
    rest(&mut r);
    r.picture("t-find");
    r.key(egui::Key::Escape, egui::Modifiers::NONE);
    for (p, n) in [(Panel::All, "all"), (Panel::Edit, "edit"), (Panel::Comment, "comment"), (Panel::Organize, "organize"), (Panel::Sign, "sign"), (Panel::Redact, "redact"), (Panel::Convert, "convert"), (Panel::Create, "create")] {
        r.app.show_panel(p);
        r.picture(&format!("t-{n}"));
    }
    r.app.ask_print();
    r.picture("t-print");
    r.app.dialog = None;
    r.app.open_ocr();
    r.picture("t-ocr");
    r.app.dialog = None;
    r.app.open_convert(To::Word);
    r.picture("t-word");
    r.app.dialog = None;
    r.app.open_watermark();
    r.picture("t-watermark");
    r.app.dialog = None;
    r.app.goto = Some(r.app.pages.len() / 2);
    r.size = Some(egui::vec2(640.0, 480.0));
    rest(&mut r);
    r.picture("t-small");
}

/// Prints the programs that Windows offers under "Open with" for PDFs. FOLIO_SAMPLE names one that has to be there.
#[test]
#[ignore]
fn open_with_for_pdfs() {
    use windows::Win32::UI::Shell::*;
    use windows::core::w;
    let mut names = vec![];
    unsafe {
        let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED);
        for filter in [ASSOC_FILTER_RECOMMENDED, ASSOC_FILTER_NONE] {
            let all = SHAssocEnumHandlers(w!(".pdf"), filter).unwrap();
            loop {
                let mut one = [None];
                let mut n = 0;
                if all.Next(&mut one, Some(&mut n)).is_err() || n == 0 { break; }
                let h = one[0].take().unwrap();
                names.push((filter == ASSOC_FILTER_RECOMMENDED, h.GetUIName().unwrap().to_string().unwrap(), h.GetName().unwrap().to_string().unwrap()));
            }
        }
    }
    for n in &names { println!("{}  {}  ({})", if n.0 { "recommended" } else { "all        " }, n.1, n.2); }
    if let Ok(want) = std::env::var("FOLIO_SAMPLE") {
        assert!(names.iter().any(|n| n.0 && n.1 == want), "{want} is not offered");
    }
}
