//! Shared controls for every Topology Audio plugin: knob, selector, segment meter, panel, header,
//! footer and the topology mark. Graphite (design/DESIGN.md): flat graphite surfaces, fine borders,
//! 2 px controls; the product accent expresses values and is never the only cue.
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
    p.add(Shape::Path(PathShape::line(pts, Stroke::new(w, col))));
}

/// The seven-node topology mark (brand/logo.svg, 90 x 90 view box) drawn into a square.
/// Below about 40 px the strokes and nodes are held at a legible minimum, as the brand sheet allows.
pub fn mark(p: &egui::Painter, rect: Rect, col: Color32) {
    let k = rect.width().min(rect.height()) / 90.0;
    let at = |x: f32, y: f32| pos2(rect.left() + x * k, rect.top() + y * k);
    let stroke = Stroke::new((2.8 * k).max(1.25), col);
    for line in [
        &[(10.0, 10.0), (45.0, 10.0), (80.0, 45.0), (45.0, 45.0), (10.0, 80.0)][..],
        &[(80.0, 10.0), (45.0, 45.0), (80.0, 80.0)][..],
    ] {
        let pts: Vec<Pos2> = line.iter().map(|&(x, y)| at(x, y)).collect();
        p.add(Shape::Path(PathShape::line(pts, stroke)));
    }
    let r = (4.5 * k).max(2.0);
    for (x, y) in [(10.0, 10.0), (45.0, 10.0), (80.0, 10.0), (45.0, 45.0), (80.0, 45.0), (10.0, 80.0), (80.0, 80.0)] {
        p.circle_filled(at(x, y), r, col);
    }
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

// ---------- dial painting ----------

/// The scale of a dial: see [`Knob::scale`].
#[derive(Clone, Copy, Debug)]
pub struct DialScale {
    pub majors: usize,
    pub minor_per: usize,
    pub label_every: usize,
    /// numerals at the majors (only drawn at 100 px and up)
    pub numerals: bool,
    /// positive numerals get a plus sign (a bipolar control)
    pub signed: bool,
}
impl Default for DialScale {
    fn default() -> Self {
        Self { majors: 11, minor_per: 5, label_every: 2, numerals: true, signed: false }
    }
}

/// Track, value arc, cap and pointer of a dial whose geometry unit is `s`.
fn paint_body(painter: &egui::Painter, c: Pos2, s: f32, norm: f32, origin: f32, hot: bool, acc: Color32) {
    let (lo, hi) = if norm < origin { (norm, origin) } else { (origin, norm) };
    // track + value arc in the product accent
    let ring_r = 37.0 * s;
    arc(painter, c, ring_r, START, START + SWEEP, 4.5 * s, BG_DEEP);
    if hi - lo > 1e-3 {
        arc(painter, c, ring_r, START + SWEEP * lo, START + SWEEP * hi, (2.5 * s).max(2.0), if hot { accent_hi(acc) } else { acc });
    }
    // flat cap with a fine border + pointer
    let cap_r = 29.0 * s;
    painter.circle_filled(c, cap_r, if hot { RAISED_HI } else { RAISED });
    painter.circle_stroke(c, cap_r, Stroke::new(1.0_f32, if hot { MUTED } else { EDGE }));
    let a = START + SWEEP * norm.clamp(0.0, 1.0);
    let (u, v) = (a.cos(), a.sin());
    painter.line_segment([pos2(c.x + 9.0 * s * u, c.y + 9.0 * s * v), pos2(c.x + 26.0 * s * u, c.y + 26.0 * s * v)], Stroke::new((2.0 * s).max(1.6), TEXT));
}

/// [`paint_dial`] with numerals at chosen positions: `marks` are (normalised position, text),
/// for scales whose round numbers do not fall at even steps (a logarithmic frequency or time
/// range). Minor ticks stay evenly spaced; each mark gets a major tick and its numeral.
#[allow(clippy::too_many_arguments)]
pub fn paint_dial_marks(painter: &egui::Painter, c: Pos2, d: f32, norm: f32, origin: f32, hot: bool, acc: Color32, marks: &[(f32, String)]) {
    let numbered = d >= 100.0;
    let s = d / if numbered { 140.0 } else { 100.0 };
    let minor = if numbered { 41 } else { 21 };
    for i in 0..minor {
        let a = START + SWEEP * i as f32 / (minor - 1) as f32;
        let (r0, r1) = (48.0 * s, 44.0 * s);
        painter.line_segment([pos2(c.x + r0 * a.cos(), c.y + r0 * a.sin()), pos2(c.x + r1 * a.cos(), c.y + r1 * a.sin())], Stroke::new(1.0_f32, FAINT));
    }
    for (n, t) in marks {
        let a = START + SWEEP * n.clamp(0.0, 1.0);
        let (r0, r1) = (48.0 * s, 42.0 * s);
        painter.line_segment([pos2(c.x + r0 * a.cos(), c.y + r0 * a.sin()), pos2(c.x + r1 * a.cos(), c.y + r1 * a.sin())], Stroke::new(1.3_f32, MUTED));
        if numbered {
            let end = *n <= 0.001 || *n >= 0.999;
            let (rx, ry) = (60.0 * s * a.cos(), 60.0 * s * a.sin() + if end { 1.5 * s } else { 0.0 });
            painter.text(pos2(c.x + rx, c.y + ry), Align2::CENTER_CENTER, minus(t), num_font((10.0 * s).max(8.5)), MUTED);
        }
    }
    paint_body(painter, c, s, norm, origin, hot, acc);
}

/// Paint the Topology dial (BENCH.md) centred on `c` in a square of side `d`: tick scale with
/// numerals, carbon track, value arc from `origin` to `norm` in `acc`, flat cap and pointer.
/// `norm` and `origin` are 0..1 over the 270 degree sweep. `numeral` gives the text for a
/// normalised position. Every product draws its dials with this, so they all match; [`Knob`]
/// adds the label, value field and parameter handling around it.
#[allow(clippy::too_many_arguments)]
pub fn paint_dial(painter: &egui::Painter, c: Pos2, d: f32, norm: f32, origin: f32, hot: bool, acc: Color32, scale: &DialScale, numeral: &dyn Fn(f32) -> String) {
    let numbered = d >= 100.0;
    // geometry is in units of a 140-unit square (numbered) or a 100-unit one
    let s = d / if numbered { 140.0 } else { 100.0 };
    let (majors, per) = if numbered { (scale.majors.max(2), scale.minor_per.max(1)) } else { (5, 5) };
    let ticks = (majors - 1) * per + 1;
    let mut last_numeral = String::new();
    for i in 0..ticks {
        let a = START + SWEEP * i as f32 / (ticks - 1) as f32;
        let major = i % per == 0;
        let (r0, r1) = (48.0 * s, if major { 42.0 } else { 44.0 } * s);
        painter.line_segment(
            [pos2(c.x + r0 * a.cos(), c.y + r0 * a.sin()), pos2(c.x + r1 * a.cos(), c.y + r1 * a.sin())],
            Stroke::new(if major { 1.3_f32 } else { 1.0 }, if major { MUTED } else { FAINT }),
        );
        if numbered && scale.numerals && major && (i / per) % scale.label_every.max(1) == 0 {
            let n = (i / per) as f32 / (majors - 1) as f32;
            let mut t = numeral(n).trim().to_string();
            // a formatter that writes its own unit ("120 Hz"): the scale shows the number only
            if let Some((num, _unit)) = t.split_once(' ') {
                t = num.to_string();
            }
            // "5.00" and "5.0" read as "5" on a scale; "2.5" stays
            if t.contains('.') {
                t = t.trim_end_matches('0').trim_end_matches('.').to_string();
            }
            if scale.signed && n > origin + 1e-4 && !t.starts_with('+') {
                t.insert(0, '+');
            }
            // a scale whose first steps read the same ("Off", "Off") shows the text once
            if t == last_numeral {
                continue;
            }
            last_numeral = t.clone();
            // the end numerals sit a little lower so they clear the last ticks
            let end = i == 0 || i == ticks - 1;
            let (rx, ry) = (60.0 * s * a.cos(), 60.0 * s * a.sin() + if end { 1.5 * s } else { 0.0 });
            painter.text(pos2(c.x + rx, c.y + ry), Align2::CENTER_CENTER, minus(&t), num_font((10.0 * s).max(8.5)), MUTED);
        }
    }
    paint_body(painter, c, s, norm, origin, hot, acc);
}

// ---------- knob ----------

/// Rotary dial bound to any nih-plug parameter. At 100 px and up it carries a numbered scale
/// (BENCH.md); smaller dials keep the ticks and drop the numerals.
pub struct Knob<'a, P: Param> {
    param: &'a P,
    setter: &'a ParamSetter<'a>,
    label: Option<&'a str>,
    diameter: f32,
    bipolar: bool,
    majors: usize,
    minor_per: usize,
    label_every: usize,
    numerals: bool,
    /// numerals at chosen positions instead of evenly spaced ones (see [`Knob::marks`])
    marks: Option<Vec<(f32, String)>>,
}

impl<'a, P: Param> Knob<'a, P> {
    pub fn new(param: &'a P, setter: &'a ParamSetter<'a>) -> Self {
        Self { param, setter, label: None, diameter: KNOB, bipolar: false, majors: 11, minor_per: 5, label_every: 2, numerals: true, marks: None }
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
    /// The Bench strip dial with its numbered scale.
    pub fn dial(self) -> Self {
        self.size(DIAL)
    }
    /// Value arc starts at the default (centre) instead of the minimum.
    pub fn bipolar(mut self) -> Self {
        self.bipolar = true;
        self
    }
    /// Ticks without numerals, for a scale whose steps do not read as plain numbers (a
    /// logarithmic frequency or time dial whose unit changes along the way).
    pub fn plain(mut self) -> Self {
        self.numerals = false;
        self
    }
    /// Scale: `majors` major ticks across the sweep, `minor_per` steps between two majors, a
    /// numeral at every `label_every`-th major. The default (11, 5, 2) suits a 0 to 10 dial.
    pub fn scale(mut self, majors: usize, minor_per: usize, label_every: usize) -> Self {
        self.majors = majors.max(2);
        self.minor_per = minor_per.max(1);
        self.label_every = label_every.max(1);
        self
    }

    pub fn show(self, ui: &mut Ui) -> Response {
        let d = self.diameter;
        let numbered = d >= 100.0;
        let w = if numbered { d + 4.0 } else { (d + 26.0).max(84.0) };
        let (label_h, value_h) = (15.0, 22.0);
        let (rect, mut resp) = ui.allocate_exact_size(vec2(w, label_h + d + 3.0 + value_h), Sense::click_and_drag());
        let c = pos2(rect.center().x, rect.top() + label_h + d * 0.5);
        let p = self.param;
        let setter = self.setter;

        // interaction
        let id = resp.id;
        if resp.drag_started_by(egui::PointerButton::Primary) {
            setter.begin_set_parameter(p);
            ui.memory_mut(|m| m.data.insert_temp(id, p.unmodulated_normalized_value()));
        }
        if resp.dragged_by(egui::PointerButton::Primary) {
            let fine = ui.input(|i| i.modifiers.shift);
            let dy = -resp.drag_delta().y + resp.drag_delta().x * 0.25;
            let mut acc: f32 = ui.memory(|m| m.data.get_temp(id)).unwrap_or(p.unmodulated_normalized_value());
            acc = (acc + dy * DRAG_PER_PX * if fine { FINE } else { 1.0 }).clamp(0.0, 1.0);
            ui.memory_mut(|m| m.data.insert_temp(id, acc));
            setter.set_parameter_normalized(p, acc);
            resp.mark_changed();
        }
        if resp.drag_stopped_by(egui::PointerButton::Primary) {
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

        // drawing: the shared dial (also used by products that draw their own controls)
        let painter = ui.painter_at(rect.expand(4.0));
        let hot = resp.dragged() || resp.hovered();
        let numbered = d >= 100.0;
        let s = d / if numbered { 140.0 } else { 100.0 };
        // the hub's value while one is in effect (see link.rs), else the parameter's
        let norm = crate::link::shown_normalized(p);
        let origin = if self.bipolar { p.default_normalized_value() } else { 0.0 };
        let acc = accent(ui.ctx());
        let scale = DialScale { majors: self.majors, minor_per: self.minor_per, label_every: self.label_every, numerals: self.numerals, signed: self.bipolar };
        match &self.marks {
            Some(marks) => paint_dial_marks(&painter, c, d, norm, origin, hot, acc, marks),
            None => paint_dial(&painter, c, d, norm, origin, hot, acc, &scale, &|n| p.normalized_value_to_string(n, false)),
        }

        // label + value field
        let label = self.label.map(str::to_string).unwrap_or_else(|| p.name().to_string());
        let lg = label_galley(ui, &label);
        painter.galley(pos2(rect.center().x - lg.size().x * 0.5, rect.top()), lg, MUTED);
        let val = minus(&p.normalized_value_to_string(norm, true));
        let vg = ui.fonts(|f| f.layout_no_wrap(val, value_font(), TEXT));
        let vr = Rect::from_center_size(pos2(rect.center().x, rect.bottom() - value_h * 0.5), vec2((vg.size().x + 16.0).max(52.0), 20.0));
        painter.rect_filled(vr, CornerRadius::same(R_CONTROL), BG_DEEP);
        painter.rect_stroke(vr, CornerRadius::same(R_CONTROL), Stroke::new(1.0_f32, if resp.dragged() { acc } else { EDGE }), egui::StrokeKind::Inside);
        painter.galley(vr.center() - vg.size() * 0.5, vg, TEXT);
        // links and humanize (modui.rs): right-click menu, modulation arc, depth bar
        let mut hint = "Drag to change, Shift for fine, double-click to reset";
        if let Some(mu) = crate::modui::ModUi::get(ui.ctx()) {
            mu.dial(ui, &resp, p.as_ptr(), c, s, norm);
            hint = "Drag to change, Shift for fine, double-click to reset. Right-click to link or humanize";
        }
        resp.on_hover_text(hint)
    }
}

impl<'a, P: Param<Plain = f32>> Knob<'a, P> {
    /// Numerals at these plain values (in the parameter's units, within its range), for a range
    /// whose round numbers do not fall at even steps: `&[1.0, 10.0, 100.0, 1000.0]` on a
    /// logarithmic time dial. The text is the value without its unit.
    pub fn marks(mut self, values: &[f32]) -> Self {
        let p = self.param;
        let list = values
            .iter()
            .map(|v| {
                let n = p.preview_normalized(*v);
                let mut t = p.normalized_value_to_string(n, false).trim().to_string();
                let mut kilo = false;
                if let Some((num, unit)) = t.split_once(' ') {
                    // "2.0 kHz" reads "2k" on a scale; other units are left out
                    kilo = unit.starts_with('k');
                    t = num.to_string();
                }
                if t.contains('.') {
                    t = t.trim_end_matches('0').trim_end_matches('.').to_string();
                }
                if kilo {
                    t.push('k');
                }
                (n, t)
            })
            .collect();
        self.marks = Some(list);
        self
    }
}

// ---------- control strip ----------

/// One group of the Bench control strip. Groups follow the signal order; every group after the
/// first starts with a 1 px vertical rule. Use inside the strip, which lays groups out left to right.
pub fn group<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    if ui.cursor().left() > ui.max_rect().left() + 0.5 {
        let (r, _) = ui.allocate_exact_size(vec2(25.0, ui.available_height()), Sense::hover());
        ui.painter().vline(r.center().x, r.y_range(), Stroke::new(1.0_f32, EDGE));
    }
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        add(ui)
    })
    .inner
}

/// A fixed-width vertical stack inside a strip group (selectors above dials, or several selectors).
pub fn column<R>(ui: &mut Ui, width: f32, add: impl FnOnce(&mut Ui) -> R) -> R {
    ui.allocate_ui_with_layout(vec2(width, ui.available_height()), egui::Layout::top_down(egui::Align::Min), |ui| {
        ui.set_width(width);
        ui.spacing_mut().item_spacing = vec2(0.0, 6.0);
        add(ui)
    })
    .inner
}

/// Dials side by side inside a [`column`].
pub fn row<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        add(ui)
    })
    .inner
}

/// One row of a control strip that has more than one (put rows in a [`column`]).
pub fn strip_row<R>(ui: &mut Ui, height: f32, add: impl FnOnce(&mut Ui) -> R) -> R {
    ui.allocate_ui_with_layout(vec2(ui.available_width(), height), egui::Layout::left_to_right(egui::Align::Min), |ui| {
        ui.set_height(height);
        ui.spacing_mut().item_spacing.x = 0.0;
        add(ui)
    })
    .inner
}

/// Small table of fixed facts about the model (caps label, mono value), for the strip.
pub fn facts(ui: &mut Ui, rows: &[(&str, &str)]) {
    egui::Grid::new(ui.id().with("facts")).num_columns(2).spacing(vec2(14.0, 4.0)).show(ui, |ui| {
        for (k, v) in rows {
            let g = label_galley(ui, k);
            let (r, _) = ui.allocate_exact_size(g.size(), Sense::hover());
            ui.painter().galley(r.min, g, MUTED);
            ui.label(egui::RichText::new(*v).font(num_font(11.0)).color(TEXT));
            ui.end_row();
        }
    });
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
        let (h, label_h) = (28.0, 18.0);
        let acc = accent(ui.ctx());
        let (rect, mut resp) = ui.allocate_exact_size(vec2(total, label_h + h), Sense::hover());
        let painter = ui.painter_at(rect.expand(4.0));
        let label = self.label.map(str::to_string).unwrap_or_else(|| p.name().to_string());
        painter.galley(pos2(rect.left() + 2.0, rect.top()), label_galley(ui, &label), MUTED);

        let bar = Rect::from_min_size(pos2(rect.left(), rect.top() + label_h), vec2(total, h));
        painter.rect_filled(bar, CornerRadius::same(R_CONTROL), BG_DEEP);
        painter.rect_stroke(bar, CornerRadius::same(R_CONTROL), Stroke::new(1.0_f32, EDGE), egui::StrokeKind::Inside);

        let cur = (crate::link::shown_normalized(p) * steps as f32).round() as usize;
        let mut x = bar.left() + 3.0;
        for (i, l) in labels.iter().enumerate() {
            let w = seg_w[i] * k;
            let seg = Rect::from_min_size(pos2(x, bar.top() + 3.0), vec2(w, h - 6.0));
            let sresp = ui.interact(seg, resp.id.with(i), Sense::click());
            let on = i == cur;
            if on {
                // raised fill plus an accent rule, so the choice does not depend on colour alone
                painter.rect_filled(seg, CornerRadius::same(R_CONTROL), RAISED_HI);
                painter.line_segment(
                    [pos2(seg.left() + 4.0, seg.bottom() - 1.0), pos2(seg.right() - 4.0, seg.bottom() - 1.0)],
                    Stroke::new(2.0_f32, acc),
                );
            } else if sresp.hovered() {
                painter.rect_filled(seg, CornerRadius::same(R_CONTROL), Color32::from_white_alpha(8));
            }
            let col = if on || sresp.hovered() { TEXT } else { MUTED };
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

/// Segment meter (read-only). `value_db` in dB; gain reduction lights from the right.
pub fn meter(ui: &mut Ui, label: &str, value_db: f32, range_db: f32, gain_reduction: bool) {
    let (rect, _) = ui.allocate_exact_size(vec2(170.0, 30.0), Sense::hover());
    let painter = ui.painter_at(rect.expand(4.0));
    painter.galley(rect.left_top(), label_galley(ui, label), MUTED);
    let txt = if gain_reduction {
        if value_db.abs() < 0.05 { "0.0 dB".to_string() } else { minus(&format!("-{:.1} dB", value_db.abs())) }
    } else if value_db <= -range_db + 0.5 {
        "\u{2212}inf".to_string()
    } else {
        minus(&format!("{:.1} dB", value_db))
    };
    painter.text(pos2(rect.right(), rect.top() + 6.0), Align2::RIGHT_CENTER, txt, FontId::new(11.0, mono()), TEXT);
    let trough = Rect::from_min_size(pos2(rect.left(), rect.top() + 17.0), vec2(rect.width(), 10.0));
    painter.rect_filled(trough, CornerRadius::same(1), BG_DEEP);
    painter.rect_stroke(trough, CornerRadius::same(1), Stroke::new(1.0_f32, EDGE), egui::StrokeKind::Inside);
    let acc = accent(ui.ctx());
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
            UNLIT
        } else if !gain_reduction && value_db > -0.1 && i >= segs - 2 {
            CRITICAL
        } else {
            acc
        };
        painter.rect_filled(s, CornerRadius::ZERO, col);
    }
}

// ---------- panel / header / footer ----------

/// Flat graphite panel with a 1 px border and an accent-ticked title. Panels in one row share the tallest height.
pub fn section<R>(ui: &mut Ui, title: &str, add: impl FnOnce(&mut Ui) -> R) -> R {
    let row_key = ui.id().with("ij_row_h");
    let row_h: f32 = ui.ctx().data(|d| d.get_temp(row_key)).unwrap_or(0.0);
    let bg = ui.painter().add(Shape::Noop);
    let inner = egui::Frame::new().inner_margin(egui::Margin { left: 18, right: 18, top: 14, bottom: 16 }).show(ui, |ui| {
        ui.set_min_height((row_h - 30.0).max(0.0));
        ui.vertical(|ui| {
            let g = label_galley(ui, title);
            let (r, _) = ui.allocate_exact_size(vec2(g.size().x + 14.0, g.size().y), Sense::hover());
            let tick = Rect::from_center_size(pos2(r.left() + 3.0, r.center().y), vec2(4.0, 4.0));
            ui.painter().rect_filled(tick, CornerRadius::ZERO, accent(ui.ctx()));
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

/// Window background: flat canvas.
pub fn background(ui: &Ui, r: Rect) {
    ui.painter().rect_filled(r, CornerRadius::ZERO, BG);
}

/// The model name without a brand prefix ("IronJaw FET-76" and "Topology FET-76" both give "FET-76").
pub fn short_name(name: &str) -> &str {
    name.strip_prefix("IronJaw ").or_else(|| name.strip_prefix("Topology ")).unwrap_or(name)
}

/// Device header: topology mark, compact TOPOLOGY AUDIO wordmark, model name, device tag, meters
/// on the right. The mark and wordmark are neutral; signal green is kept for connected states.
pub fn header(ui: &mut Ui, name: &str, tag: &str, meters: impl FnOnce(&mut Ui)) {
    header_with_badge(ui, name, tag, None, meters)
}

/// Like [`header`], with an optional short orange-outlined badge after the tag (the "linked" mark
/// when the hub identifies this instance). Flat: no glow.
pub fn header_with_badge(ui: &mut Ui, name: &str, tag: &str, badge: Option<&str>, meters: impl FnOnce(&mut Ui)) {
    ui.horizontal(|ui| {
        let (mr, _) = ui.allocate_exact_size(vec2(34.0, 40.0), Sense::hover());
        mark(ui.painter(), Rect::from_center_size(mr.center(), vec2(30.0, 30.0)), TEXT);
        ui.add_space(4.0);
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 3.0;
            let wm = spaced(ui, "TOPOLOGY AUDIO", FontId::new(9.5, medium()), MUTED, 0.26);
            let (r, _) = ui.allocate_exact_size(wm.size(), Sense::hover());
            ui.painter().galley(r.min, wm, MUTED);
            ui.horizontal(|ui| {
                let short = short_name(name);
                ui.label(egui::RichText::new(short).font(title_font()).color(TEXT));
                ui.add_space(6.0);
                let g = spaced(ui, &tag.to_uppercase(), FontId::new(9.5, medium()), MUTED, 0.12);
                let (r, _) = ui.allocate_exact_size(g.size() + vec2(18.0, 9.0), Sense::hover());
                let r = r.translate(vec2(0.0, 2.0));
                ui.painter().rect_filled(r, CornerRadius::same(R_CONTROL), BG_DEEP);
                ui.painter().rect_stroke(r, CornerRadius::same(R_CONTROL), Stroke::new(1.0_f32, EDGE), egui::StrokeKind::Inside);
                ui.painter().galley(r.center() - g.size() * 0.5, g, MUTED);
                if let Some(b) = badge {
                    ui.add_space(4.0);
                    let g = spaced(ui, &b.to_uppercase(), FontId::new(9.5, medium()), ORANGE, 0.12);
                    let (r, _) = ui.allocate_exact_size(g.size() + vec2(18.0, 9.0), Sense::hover());
                    let r = r.translate(vec2(0.0, 2.0));
                    ui.painter().rect_filled(r, CornerRadius::same(255), BG_DEEP);
                    ui.painter().rect_stroke(r, CornerRadius::same(255), Stroke::new(1.0_f32, ORANGE), egui::StrokeKind::Inside);
                    ui.painter().galley(r.center() - g.size() * 0.5, g, ORANGE);
                }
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
