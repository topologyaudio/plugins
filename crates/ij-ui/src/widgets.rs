//! Shared controls for every IronJaw plugin: knob, selector, LED meter, panel, header, footer.
//! Flat matte grey; orange is the one accent tone and expresses values (design/DESIGN.md).
//! Controls talk to nih-plug through normalised values with begin/set/end gestures, so automation
//! recording and undo behave the same in every plugin.
use crate::theme::*;
use nih_plug::prelude::{Param, ParamSetter};
use nih_plug_egui::egui::{
    self,
    epaint::{PathShape, RectShape},
    pos2,
    text::LayoutJob,
    vec2, Align2, Color32, CornerRadius, FontId, Galley, Pos2, Rect, Response, Sense, Shape, Stroke, TextFormat,
    Ui,
};
use std::f32::consts::PI;
use std::sync::Arc;

const DRAG_PER_PX: f32 = 0.005;
const FINE: f32 = 0.1;
const START: f32 = 0.75 * PI;
const SWEEP: f32 = 1.5 * PI;

// ---------- painting helpers ----------

fn arc(p: &egui::Painter, c: Pos2, r: f32, a0: f32, a1: f32, w: f32, col: Color32) {
    if (a1 - a0).abs() < 1e-4 {
        return;
    }
    let n = (((a1 - a0).abs() / (PI / 60.0)).ceil() as usize).max(2);
    let pts: Vec<Pos2> = (0..=n)
        .map(|i| {
            let a = a0 + (a1 - a0) * i as f32 / n as f32;
            pos2(c.x + r * a.cos(), c.y + r * a.sin())
        })
        .collect();
    let (first, last) = (pts[0], *pts.last().unwrap());
    p.add(Shape::Path(PathShape::line(pts, Stroke::new(w, col))));
    // round caps
    p.circle_filled(first, w * 0.5, col);
    p.circle_filled(last, w * 0.5, col);
}

/// Letter-spaced single-line text.
pub fn spaced(ui: &Ui, text: &str, font: FontId, color: Color32, tracking: f32) -> Arc<Galley> {
    let mut job = LayoutJob::default();
    let extra = font.size * tracking;
    job.append(text, 0.0, TextFormat { font_id: font, color, extra_letter_spacing: extra, ..Default::default() });
    ui.fonts(|f| f.layout_job(job))
}

fn label_galley(ui: &Ui, s: &str) -> Arc<Galley> {
    spaced(ui, &s.to_uppercase(), label_font(), MUTED, 0.08)
}

// ---------- knob ----------

/// Rotary knob bound to any nih-plug parameter.
pub struct Knob<'a, P: Param> {
    param: &'a P,
    setter: &'a ParamSetter<'a>,
    label: Option<&'a str>,
    diameter: f32,
    bipolar: bool,
}

impl<'a, P: Param> Knob<'a, P> {
    pub fn new(param: &'a P, setter: &'a ParamSetter<'a>) -> Self {
        Self { param, setter, label: None, diameter: KNOB, bipolar: false }
    }
    pub fn label(mut self, l: &'a str) -> Self {
        self.label = Some(l);
        self
    }
    pub fn size(mut self, d: f32) -> Self {
        self.diameter = d;
        self
    }
    /// Large primary control.
    pub fn big(self) -> Self {
        self.size(KNOB_BIG)
    }
    /// Value arc starts at the default (centre) instead of the minimum.
    pub fn bipolar(mut self) -> Self {
        self.bipolar = true;
        self
    }

    pub fn show(self, ui: &mut Ui) -> Response {
        let d = self.diameter;
        let w = (d + 26.0).max(84.0);
        let (label_h, value_h) = (18.0, 24.0);
        let (rect, mut resp) = ui.allocate_exact_size(vec2(w, label_h + d + 12.0 + value_h), Sense::click_and_drag());
        let c = pos2(rect.center().x, rect.top() + label_h + 5.0 + d * 0.5);
        let p = self.param;
        let setter = self.setter;

        // interaction
        let id = resp.id;
        if resp.drag_started() {
            setter.begin_set_parameter(p);
            ui.memory_mut(|m| m.data.insert_temp(id, p.unmodulated_normalized_value()));
        }
        if resp.dragged() {
            let fine = ui.input(|i| i.modifiers.shift);
            let dy = -resp.drag_delta().y + resp.drag_delta().x * 0.25;
            let mut acc: f32 = ui.memory(|m| m.data.get_temp(id)).unwrap_or(p.unmodulated_normalized_value());
            acc = (acc + dy * DRAG_PER_PX * if fine { FINE } else { 1.0 }).clamp(0.0, 1.0);
            ui.memory_mut(|m| m.data.insert_temp(id, acc));
            setter.set_parameter_normalized(p, acc);
            resp.mark_changed();
        }
        if resp.drag_stopped() {
            setter.end_set_parameter(p);
        }
        if resp.double_clicked() || (resp.clicked() && ui.input(|i| i.modifiers.command)) {
            setter.begin_set_parameter(p);
            setter.set_parameter_normalized(p, p.default_normalized_value());
            setter.end_set_parameter(p);
            resp.mark_changed();
        }
        if resp.hovered() {
            let scroll = ui.input(|i| i.smooth_scroll_delta.y);
            if scroll.abs() > 0.0 {
                let step = match p.step_count() {
                    Some(n) if n > 0 => scroll.signum() / n as f32,
                    _ => scroll * 0.0015,
                };
                setter.begin_set_parameter(p);
                setter.set_parameter_normalized(p, (p.unmodulated_normalized_value() + step).clamp(0.0, 1.0));
                setter.end_set_parameter(p);
                resp.mark_changed();
            }
        }

        // drawing (flat)
        let painter = ui.painter_at(rect.expand(4.0));
        let hot = resp.dragged() || resp.hovered();
        let r = d * 0.5;
        let k = (d / KNOB_BIG).max(0.75);
        let norm = p.modulated_normalized_value();
        let origin = if self.bipolar { p.default_normalized_value() } else { 0.0 };
        let (lo, hi) = if norm < origin { (norm, origin) } else { (origin, norm) };

        // grey tick scale
        let big = d >= 80.0;
        let ticks = if big { 41 } else { 21 };
        let major_every = if big { 10 } else { 5 };
        for i in 0..ticks {
            let a = START + SWEEP * i as f32 / (ticks - 1) as f32;
            let major = i % major_every == 0;
            let (r0, r1) = (r - 1.0, r - if major { 5.5 } else { 3.5 } * k);
            painter.line_segment(
                [pos2(c.x + r0 * a.cos(), c.y + r0 * a.sin()), pos2(c.x + r1 * a.cos(), c.y + r1 * a.sin())],
                Stroke::new(if major { 1.4_f32 } else { 1.0 }, if major { MUTED } else { FAINT }),
            );
        }

        // track + orange value arc
        let ring_r = r - 10.0 * k;
        let ring_w = 3.5 * k;
        arc(&painter, c, ring_r, START, START + SWEEP, ring_w + 1.5, BG_DEEP);
        if hi - lo > 1e-3 {
            arc(&painter, c, ring_r, START + SWEEP * lo, START + SWEEP * hi, ring_w, if hot { ORANGE_HI } else { ORANGE });
        }

        // flat cap + orange pointer
        let cap_r = ring_r - 8.0 * k;
        painter.circle_filled(c, cap_r + 1.5, BG_DEEP);
        painter.circle_filled(c, cap_r, if hot { RAISED_HI } else { RAISED });
        let a = START + SWEEP * norm;
        let (u, v) = (a.cos(), a.sin());
        painter.line_segment(
            [pos2(c.x + cap_r * 0.40 * u, c.y + cap_r * 0.40 * v), pos2(c.x + cap_r * 0.84 * u, c.y + cap_r * 0.84 * v)],
            Stroke::new(2.4_f32, ORANGE),
        );

        // label + value pill
        let label = self.label.map(str::to_string).unwrap_or_else(|| p.name().to_string());
        let lg = label_galley(ui, &label);
        painter.galley(pos2(rect.center().x - lg.size().x * 0.5, rect.top()), lg, MUTED);
        let val = p.normalized_value_to_string(norm, true);
        let vg = ui.fonts(|f| f.layout_no_wrap(val, value_font(), if resp.dragged() { ORANGE } else { TEXT }));
        let vr = Rect::from_center_size(pos2(rect.center().x, rect.bottom() - value_h * 0.5), vec2(vg.size().x + 20.0, 21.0));
        painter.rect_filled(vr, CornerRadius::same(255), BG_DEEP);
        painter.galley(vr.center() - vg.size() * 0.5, vg, TEXT);
        resp.on_hover_text("Drag to change, Shift for fine, double-click to reset")
    }
}

// ---------- selector ----------

/// Track of segments for a stepped (choice) parameter.
pub struct Segmented<'a, P: Param> {
    param: &'a P,
    setter: &'a ParamSetter<'a>,
    label: Option<&'a str>,
    width: f32,
}

impl<'a, P: Param> Segmented<'a, P> {
    pub fn new(param: &'a P, setter: &'a ParamSetter<'a>) -> Self {
        Self { param, setter, label: None, width: 0.0 }
    }
    pub fn label(mut self, l: &'a str) -> Self {
        self.label = Some(l);
        self
    }
    /// total width; 0 = fit labels
    pub fn width(mut self, w: f32) -> Self {
        self.width = w;
        self
    }

    pub fn show(self, ui: &mut Ui) -> Response {
        let p = self.param;
        let steps = p.step_count().unwrap_or(1).max(1);
        let n = steps + 1;
        let labels: Vec<String> = (0..n).map(|i| p.normalized_value_to_string(i as f32 / steps as f32, false)).collect();
        let font = FontId::new(12.0, medium());
        let seg_w: Vec<f32> =
            labels.iter().map(|l| ui.fonts(|f| f.layout_no_wrap(l.clone(), font.clone(), TEXT).size().x) + 18.0).collect();
        let natural: f32 = seg_w.iter().sum::<f32>() + 6.0;
        let total = if self.width > 0.0 { self.width.max(natural) } else { natural };
        let k = (total - 6.0) / (natural - 6.0);
        let (h, label_h) = (32.0, 18.0);
        let (rect, mut resp) = ui.allocate_exact_size(vec2(total, label_h + h), Sense::hover());
        let painter = ui.painter_at(rect.expand(4.0));
        let label = self.label.map(str::to_string).unwrap_or_else(|| p.name().to_string());
        painter.galley(pos2(rect.left() + 2.0, rect.top()), label_galley(ui, &label), MUTED);

        let bar = Rect::from_min_size(pos2(rect.left(), rect.top() + label_h), vec2(total, h));
        painter.rect_filled(bar, CornerRadius::same(16), BG_DEEP);

        let cur = (p.modulated_normalized_value() * steps as f32).round() as usize;
        let mut x = bar.left() + 3.0;
        for (i, l) in labels.iter().enumerate() {
            let w = seg_w[i] * k;
            let seg = Rect::from_min_size(pos2(x, bar.top() + 3.0), vec2(w, h - 6.0));
            let sresp = ui.interact(seg, resp.id.with(i), Sense::click());
            let on = i == cur;
            if on {
                painter.rect_filled(seg, CornerRadius::same(13), RAISED);
            } else if sresp.hovered() {
                painter.rect_filled(seg, CornerRadius::same(13), Color32::from_white_alpha(8));
            }
            let col = if on { ORANGE } else if sresp.hovered() { TEXT } else { MUTED };
            painter.text(seg.center(), Align2::CENTER_CENTER, l, font.clone(), col);
            if sresp.clicked() && !on {
                self.setter.begin_set_parameter(p);
                self.setter.set_parameter_normalized(p, i as f32 / steps as f32);
                self.setter.end_set_parameter(p);
                resp.mark_changed();
            }
            x += w;
        }
        resp
    }
}

// ---------- meter ----------

/// LED-segment meter. `value_db` in dB; gain reduction lights from the right.
pub fn meter(ui: &mut Ui, label: &str, value_db: f32, range_db: f32, gain_reduction: bool) {
    let (rect, _) = ui.allocate_exact_size(vec2(170.0, 30.0), Sense::hover());
    let painter = ui.painter_at(rect.expand(4.0));
    painter.galley(rect.left_top(), label_galley(ui, label), MUTED);
    let txt = if gain_reduction {
        if value_db.abs() < 0.05 { "0.0 dB".to_string() } else { format!("-{:.1} dB", value_db.abs()) }
    } else if value_db <= -range_db + 0.5 {
        "-inf".to_string()
    } else {
        format!("{:.1} dB", value_db)
    };
    painter.text(pos2(rect.right(), rect.top() + 6.0), Align2::RIGHT_CENTER, txt, FontId::new(11.0, medium()), TEXT);
    let trough = Rect::from_min_size(pos2(rect.left(), rect.top() + 17.0), vec2(rect.width(), 10.0));
    painter.rect_filled(trough, CornerRadius::same(5), BG_DEEP);
    let segs = 28;
    let frac = if gain_reduction {
        (value_db.abs() / range_db).clamp(0.0, 1.0)
    } else {
        ((value_db + range_db) / range_db).clamp(0.0, 1.0)
    };
    let lit = (frac * segs as f32).round() as usize;
    let sw = (trough.width() - 6.0) / segs as f32;
    for i in 0..segs {
        let idx = if gain_reduction { segs - 1 - i } else { i };
        let x = trough.left() + 3.0 + idx as f32 * sw;
        let s = Rect::from_min_size(pos2(x + 0.75, trough.top() + 3.0), vec2(sw - 1.5, 4.0));
        let col = if i >= lit {
            Color32::from_rgb(0x26, 0x27, 0x2a)
        } else if !gain_reduction && value_db > -0.1 && i >= segs - 2 {
            CLIP
        } else {
            ORANGE
        };
        painter.rect_filled(s, CornerRadius::same(1), col);
    }
}

// ---------- panel / header / footer ----------

/// Flat matte panel with a 1 px edge and an orange-dot title. Panels in one row share the tallest height.
pub fn section<R>(ui: &mut Ui, title: &str, add: impl FnOnce(&mut Ui) -> R) -> R {
    let row_key = ui.id().with("ij_row_h");
    let row_h: f32 = ui.ctx().data(|d| d.get_temp(row_key)).unwrap_or(0.0);
    let bg = ui.painter().add(Shape::Noop);
    let inner = egui::Frame::new().inner_margin(egui::Margin { left: 18, right: 18, top: 14, bottom: 16 }).show(ui, |ui| {
        ui.set_min_height((row_h - 30.0).max(0.0));
        ui.vertical(|ui| {
            let g = label_galley(ui, title);
            let (r, _) = ui.allocate_exact_size(vec2(g.size().x + 14.0, g.size().y), Sense::hover());
            ui.painter().circle_filled(pos2(r.left() + 3.0, r.center().y), 2.5, ORANGE);
            ui.painter().galley(pos2(r.left() + 13.0, r.top()), g, MUTED);
            ui.add_space(8.0);
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = GAP;
                add(ui)
            })
            .inner
        })
        .inner
    });
    let r = inner.response.rect;
    if r.height() > row_h + 0.5 {
        ui.ctx().data_mut(|d| d.insert_temp(row_key, r.height()));
        ui.ctx().request_repaint();
    }
    ui.painter().set(
        bg,
        Shape::Rect(RectShape::new(r, CornerRadius::same(R_PANEL), PANEL, Stroke::new(1.0_f32, EDGE), egui::StrokeKind::Inside)),
    );
    inner.inner
}

/// Window background: flat matte grey.
pub fn background(ui: &Ui, r: Rect) {
    ui.painter().rect_filled(r, CornerRadius::ZERO, BG);
}

/// Device header: IRONJAW wordmark, model name, device tag, meters on the right.
pub fn header(ui: &mut Ui, name: &str, tag: &str, meters: impl FnOnce(&mut Ui)) {
    ui.horizontal(|ui| {
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 3.0;
            let wm = spaced(ui, "IRONJAW", FontId::new(10.0, medium()), ORANGE, 0.34);
            let (r, _) = ui.allocate_exact_size(wm.size(), Sense::hover());
            ui.painter().galley(r.min, wm, ORANGE);
            ui.horizontal(|ui| {
                let short = name.strip_prefix("IronJaw ").unwrap_or(name);
                ui.label(egui::RichText::new(short).font(title_font()).color(TEXT));
                ui.add_space(6.0);
                let g = spaced(ui, &tag.to_uppercase(), FontId::new(9.5, medium()), MUTED, 0.12);
                let (r, _) = ui.allocate_exact_size(g.size() + vec2(18.0, 9.0), Sense::hover());
                let r = r.translate(vec2(0.0, 2.0));
                ui.painter().rect_filled(r, CornerRadius::same(255), BG_DEEP);
                ui.painter().rect_stroke(r, CornerRadius::same(255), Stroke::new(1.0_f32, EDGE), egui::StrokeKind::Inside);
                ui.painter().galley(r.center() - g.size() * 0.5, g, MUTED);
            });
        });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = GAP;
            meters(ui);
        });
    });
    ui.add_space(16.0);
}

/// Faint footer line along the bottom edge: description left, brand + version right.
pub fn footer(ui: &Ui, area: Rect, left: &str, right: &str) {
    let y = area.bottom() - 14.0;
    let p = ui.painter();
    let f = FontId::new(10.5, egui::FontFamily::Proportional);
    p.text(pos2(area.left() + PAD, y), Align2::LEFT_CENTER, left, f.clone(), FAINT);
    p.text(pos2(area.right() - PAD, y), Align2::RIGHT_CENTER, right, f, FAINT);
}
