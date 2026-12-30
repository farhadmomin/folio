//! Folio's own line icons, drawn on a grid of 20 by 20, and the buttons that carry them.
use eframe::egui::{self, Align2, Color32, FontId, Rect, Response, Sense, Shape, Stroke, StrokeKind, Ui, Role, WidgetInfo, pos2, vec2};

/// "M" starts a line, "Z" closes it, "F" starts a filled shape, "O x,y,r" is a circle, "D x,y,r" a dot
/// and "A x,y,r,from,to" adds an arc in degrees, clockwise from the right.
pub type Icon = &'static str;

pub const MENU: Icon = "M 3,5.5 17,5.5 M 3,10 17,10 M 3,14.5 17,14.5";
pub const SELECT: Icon = "M 5,3 5,15.5 8.4,12.4 10.8,17 12.8,16 10.5,11.6 15,11.2 Z";
pub const HIGHLIGHT: Icon = "M 7,11.5 13.5,3.5 17,6.5 10.5,14 Z M 7,11.5 6,14.5 8,16 10.5,14 M 3,17.5 13,17.5";
pub const PEN: Icon = "M 4,16 5,12 14,3 17,6 8,15 Z M 12,5 15,8";
pub const BOX: Icon = "M 3.5,5 16.5,5 16.5,15 3.5,15 Z";
pub const TEXT: Icon = "M 4,6 4,4 16,4 16,6 M 10,4 10,16.5 M 7.5,16.5 12.5,16.5";
pub const SIGN: Icon = "M 3,12.5 A 5.5,7.5,3,150,390 A 9,13,1.6,200,20 A 12.5,11,2,180,360 A 16,12,1.5,180,60 M 3,17 17,17";
pub const SAVE: Icon = "M 3.5,3.5 13.5,3.5 16.5,6.5 16.5,16.5 3.5,16.5 Z M 6.5,3.5 6.5,7.5 12.5,7.5 12.5,3.5 M 6.5,16.5 6.5,11.5 13.5,11.5 13.5,16.5";
pub const OPEN: Icon = "M 3,16 3,4.5 8,4.5 9.8,6.8 15.5,6.8 15.5,9 M 3,16 5.8,9 18,9 15.2,16 Z";
pub const PRINT: Icon = "M 6,7 6,3 14,3 14,7 M 6,14 3,14 3,7 17,7 17,14 14,14 M 6,11.5 14,11.5 14,17 6,17 Z";
pub const UNDO: Icon = "M 7,4 3.5,7.5 7,11 M 3.5,7.5 12,7.5 A 12,11.5,4,270,450 8,15.5";
pub const REDO: Icon = "M 13,4 16.5,7.5 13,11 M 16.5,7.5 8,7.5 A 8,11.5,4,270,90 12,15.5";
pub const FIND: Icon = "O 8.5,8.5,5 M 12.2,12.2 17,17";
pub const PAGES: Icon = "M 6.5,3 16.5,3 16.5,14 6.5,14 Z M 3.5,6 3.5,17 13.5,17";
pub const BOOKMARK: Icon = "M 5.5,3 14.5,3 14.5,17 10,13 5.5,17 Z";
pub const UP: Icon = "M 4.5,12.5 10,7 15.5,12.5";
pub const DOWN: Icon = "M 4.5,7.5 10,13 15.5,7.5";
pub const TURN: Icon = "A 10,10.5,6,-50,235 M 14.6,2.2 14.2,6.2 10.2,5.8";
pub const TURN_LEFT: Icon = "A 10,10.5,6,230,-55 M 5.4,2.2 5.8,6.2 9.8,5.8";
pub const FIT: Icon = "M 3,4 3,16 M 17,4 17,16 M 5.5,10 14.5,10 M 8,7.5 5.5,10 8,12.5 M 12,7.5 14.5,10 12,12.5";
pub const PLUS: Icon = "O 10,10,7 M 10,6.8 10,13.2 M 6.8,10 13.2,10";
pub const MINUS: Icon = "O 10,10,7 M 6.8,10 13.2,10";
pub const NIGHT: Icon = "A 10,10,6.5,0,270 A 13.2,6.8,4.5,225,45 Z";
pub const BACK: Icon = "M 9,4.5 3.5,10 9,15.5 M 3.5,10 16.5,10";
pub const CLOSE: Icon = "M 5,5 15,15 M 15,5 5,15";
pub const EDIT: Icon = "M 9,4 3.5,4 3.5,16.5 16,16.5 16,11 M 8,12 8.7,9 14.7,3 17,5.3 11,11.3 Z";
pub const COMMENT: Icon = "M 3,4 17,4 17,13.5 9.5,13.5 6,17 6,13.5 3,13.5 Z M 6.5,7.3 13.5,7.3 M 6.5,10.2 11,10.2";
pub const ORGANIZE: Icon = "M 3,3 8.5,3 8.5,9 3,9 Z M 11.5,3 17,3 17,9 11.5,9 Z M 3,11.5 8.5,11.5 8.5,17 3,17 Z M 14.2,11.7 14.2,16.8 M 11.7,14.2 16.8,14.2";
pub const REDACT: Icon = "M 3.5,4 16.5,4 M 3.5,16 11,16 F 3,7.5 17,7.5 17,12.5 3,12.5 Z";
pub const COVER: Icon = "M 3,6 3,3 6,3 M 14,3 17,3 17,6 M 17,14 17,17 14,17 M 6,17 3,17 3,14 M 6.5,6.5 13.5,6.5 13.5,13.5 6.5,13.5 Z";
pub const OCR: Icon = "M 3,6.5 3,3 6.5,3 M 13.5,3 17,3 17,6.5 M 17,13.5 17,17 13.5,17 M 6.5,17 3,17 3,13.5 M 6.5,14 10,6 13.5,14 M 7.7,11.3 12.3,11.3";
pub const CONVERT: Icon = "M 11,17 4,17 4,3 11,3 14.5,6.5 14.5,8.5 M 8,12.5 17,12.5 M 14,9.5 17,12.5 14,15.5";
pub const CREATE: Icon = "M 15.5,9 15.5,6.5 12,3 4.5,3 4.5,17 9.5,17 M 14.5,11.5 14.5,17.5 M 11.5,14.5 17.5,14.5";
pub const PICTURE: Icon = "M 3,4 17,4 17,16 3,16 Z O 7,8,1.4 M 3,14.5 8,10.5 11,13 13.5,10.5 17,14";
pub const DELETE: Icon = "M 3.5,5.5 16.5,5.5 M 7.5,5.5 7.5,3 12.5,3 12.5,5.5 M 5,5.5 5.8,17 14.2,17 15,5.5 M 8.5,8.5 8.5,14 M 11.5,8.5 11.5,14";
pub const EXTRACT: Icon = "M 9,3 3.5,3 3.5,17 13.5,17 13.5,12 M 9,10.5 16.5,3 M 11.8,3 16.5,3 16.5,7.7";

pub const LOCK: Icon = "M 4.5,9 15.5,9 15.5,17 4.5,17 Z M 6.5,9 6.5,6.5 A 10,6.5,3.5,180,360 13.5,9 M 10,12 10,14";
pub const HEADER: Icon = "M 4,2.5 16,2.5 16,17.5 4,17.5 Z M 6.5,5.5 10,5.5 M 12.5,5.5 13.5,5.5 M 8.5,14.5 11.5,14.5";
pub const WATERMARK: Icon = "M 4,2.5 16,2.5 16,17.5 4,17.5 Z M 6.5,14 13.5,6 M 6.5,10 10,6 M 10,14 13.5,10";
pub const COMPARE: Icon = "M 3,4 8,4 8,16 3,16 Z M 12,4 17,4 17,16 12,16 Z M 10,2 10,4 M 10,6 10,8 M 10,10 10,12 M 10,14 10,16 M 10,18 10,18.5";
pub const CERTIFY: Icon = "O 10,7.5,4.5 M 7,11 5.8,17.5 10,15 14.2,17.5 13,11 M 8,7.5 9.5,9 12,6.2";
pub const ADD: Icon = "M 10,4 10,16 M 4,10 16,10";
pub const LEFT: Icon = "M 12.5,4.5 7,10 12.5,15.5";
pub const RIGHT: Icon = "M 7.5,4.5 13,10 7.5,15.5";
pub const AIM: Icon = "O 10,10,5.5 D 10,10,1.5 M 10,2 10,5 M 10,15 10,18 M 2,10 5,10 M 15,10 18,10";
pub const UNDERLINE: Icon = "M 5.5,3 5.5,9 A 10,9,4.5,180,0 14.5,3 M 4,17 16,17";
pub const STRIKE: Icon = "A 10,6.8,3.4,-25,-270 M 10,10.2 A 10,13.4,3.2,-90,155 M 3,10.2 17,10.2";
pub const NOTE: Icon = "M 3.5,3.5 16.5,3.5 16.5,11.5 11.5,16.5 3.5,16.5 Z M 16.5,11.5 11.5,11.5 11.5,16.5 M 6.5,7 13.5,7 M 6.5,10 9.5,10";
pub const STAMP: Icon = "M 8,11 A 10,5.8,3,130,410 M 12,11 15.5,11 15.5,14 4.5,14 4.5,11 8,11 M 4.5,17 15.5,17 M 8.2,8.2 8,11 M 11.8,8.2 12,11";
pub const RULER: Icon = "M 2.5,13 13,2.5 17.5,7 7,17.5 Z M 5.5,10 7.3,11.8 M 8,7.5 9,8.5 M 10.5,5 12.3,6.8";
pub const AREA: Icon = "M 4,15.5 3.5,7 11,3 16.5,9 14,16 Z D 4,15.5,1.5 D 3.5,7,1.5 D 11,3,1.5 D 16.5,9,1.5 D 14,16,1.5";

pub fn paint(p: &egui::Painter, r: Rect, color: Color32, icon: Icon) {
    let k = r.width() / 20.0;
    let stroke = Stroke::new((1.35 * k).max(1.1), color);
    let (mut line, mut fill): (Vec<egui::Pos2>, bool) = (vec![], false);
    let end = |line: &mut Vec<egui::Pos2>, fill: bool, close: bool| {
        let v = std::mem::take(line);
        if v.len() < 2 { return; }
        p.add(if fill { Shape::convex_polygon(v, color, Stroke::NONE) } else if close { Shape::closed_line(v, stroke) } else { Shape::line(v, stroke) });
    };
    let mut kind = 'P';
    for t in icon.split_whitespace() {
        match t {
            "M" | "F" => { end(&mut line, fill, false); (fill, kind) = (t == "F", 'P'); }
            "Z" => end(&mut line, fill, true),
            "O" | "D" | "A" => kind = t.chars().next().unwrap(),
            _ => {
                let v: Vec<f32> = t.split(',').filter_map(|n| n.parse().ok()).collect();
                let c = r.min + vec2(v[0], v[1]) * k;
                match kind {
                    'O' => _ = p.circle_stroke(c, v[2] * k, stroke),
                    'D' => _ = p.circle_filled(c, v[2] * k, color),
                    'A' => {
                        let n = ((v[4] - v[3]).abs() / 20.0).ceil().max(2.0) as usize;
                        line.extend((0..=n).map(|i| {
                            let a = (v[3] + (v[4] - v[3]) * i as f32 / n as f32).to_radians();
                            c + vec2(a.cos(), a.sin()) * v[2] * k
                        }));
                    }
                    _ => line.push(c),
                }
                kind = 'P';
            }
        }
    }
    end(&mut line, fill, false);
}

/// Lets the tests find things that have no text on them.
pub fn note(ui: &Ui, name: &str, r: Rect) {
    #[cfg(test)]
    ui.ctx().data_mut(|d| d.get_temp_mut_or_default::<std::collections::HashMap<String, Rect>>(egui::Id::NULL).insert(name.into(), r));
    #[cfg(not(test))]
    let _ = (ui, name, r);
}

fn back(ui: &Ui, r: Rect, resp: &Response, selected: bool) -> Color32 {
    let v = ui.visuals();
    if selected {
        ui.painter().rect_filled(r, 6.0, v.selection.bg_fill);
        return v.selection.stroke.color;
    }
    if resp.hovered() || resp.has_focus() { ui.painter().rect_filled(r, 6.0, v.widgets.hovered.weak_bg_fill); }
    v.text_color()
}

/// A square button. The name is what screen readers say, and is part of the hint.
pub fn button(ui: &mut Ui, icon: Icon, name: &str, hint: &str, selected: bool) -> Response {
    let (r, resp) = ui.allocate_exact_size(vec2(30.0, 28.0), Sense::click());
    resp.widget_info(|| WidgetInfo::selected(Role::Button, ui.is_enabled(), selected, name));
    note(ui, name, r);
    let c = back(ui, r, &resp, selected);
    paint(ui.painter(), Rect::from_center_size(r.center(), vec2(18.0, 18.0)), c, icon);
    let hint = if hint.is_empty() { name.to_string() } else { format!("{name}\n{hint}") };
    resp.on_hover_text(hint.clone()).on_disabled_hover_text(hint)
}

/// Green like the app's own icon, and red only for what takes something away.
fn tint(icon: Icon) -> Color32 {
    if icon == DELETE || icon == REDACT { Color32::from_rgb(208, 72, 66) } else { crate::ACCENT }
}

/// A tool on the first page of the tools panel: its icon above its name.
pub fn tile(ui: &mut Ui, icon: Icon, name: &str, width: f32) -> Response {
    let (r, resp) = ui.allocate_exact_size(vec2(width, 62.0), Sense::click());
    resp.widget_info(|| WidgetInfo::labeled(Role::Button, ui.is_enabled(), name));
    let v = ui.visuals();
    let lit = resp.hovered() || resp.has_focus();
    let edge = if lit { crate::ACCENT } else { Color32::TRANSPARENT };
    ui.painter().rect(r, 10.0, v.faint_bg_color, Stroke::new(1.0, edge), StrokeKind::Inside);
    paint(ui.painter(), Rect::from_center_size(pos2(r.center().x, r.top() + 23.0), vec2(22.0, 22.0)), tint(icon), icon);
    ui.painter().text(pos2(r.center().x, r.bottom() - 15.0), Align2::CENTER_CENTER, name, FontId::proportional(12.5), v.text_color());
    resp
}

/// A line in the tools panel: icon, name, and a key on the right.
pub fn row(ui: &mut Ui, icon: Icon, name: &str, end: &str, selected: bool) -> Response {
    let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 34.0), Sense::click());
    resp.widget_info(|| WidgetInfo::selected(Role::Button, ui.is_enabled(), selected, name));
    let c = back(ui, r, &resp, selected);
    paint(ui.painter(), Rect::from_center_size(pos2(r.left() + 20.0, r.center().y), vec2(20.0, 20.0)), tint(icon), icon);
    ui.painter().text(pos2(r.left() + 42.0, r.center().y), Align2::LEFT_CENTER, name, FontId::proportional(13.5), c);
    ui.painter().text(pos2(r.right() - 10.0, r.center().y), Align2::RIGHT_CENTER, end, FontId::proportional(11.5), ui.visuals().weak_text_color());
    resp
}

/// One part of the switch in the top bar. The part in use is raised.
pub fn tab(ui: &mut Ui, name: &str, selected: bool) -> Response {
    let v = ui.visuals();
    let color = if selected { v.selection.stroke.color } else { v.text_color() };
    let text = ui.painter().layout_no_wrap(name.into(), FontId::proportional(13.5), color);
    let (r, resp) = ui.allocate_exact_size(vec2(text.size().x + 20.0, 26.0), Sense::click());
    resp.widget_info(|| WidgetInfo::selected(Role::Button, ui.is_enabled(), selected, name));
    let v = ui.visuals();
    if selected {
        ui.painter().rect_filled(r, 7.0, v.selection.bg_fill);
    } else if resp.hovered() || resp.has_focus() {
        ui.painter().rect_filled(r, 7.0, v.widgets.hovered.weak_bg_fill);
    }
    let at = Align2::CENTER_CENTER.align_size_within_rect(text.size(), r).min;
    ui.painter().galley(at, text, Color32::PLACEHOLDER);
    resp
}
