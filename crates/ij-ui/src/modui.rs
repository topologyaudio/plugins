//! What the user sees of [`crate::mods`]: the right-click menu on every dial (Link to Topology
//! instance, Humanize, Manage links, Clear links), the modulation arc and depth bar drawn on a
//! linked dial, and the Manage links panel. The editor installs a [`ModUi`] each frame; a dial
//! finds it through the egui context, so plugins need no code for any of this.
use crate::mods::{Mods, Route, RouteKind, RouteStatus};
use crate::theme::*;
use crate::widgets::spaced;
use nih_plug::params::internals::ParamPtr;
use nih_plug::params::Params;
use nih_plug_egui::egui::{self, pos2, vec2, Align2, Color32, CornerRadius, Id, Pos2, Rect, Response, Sense, Stroke, Ui};
use std::f32::consts::PI;
use std::sync::Arc;

const START: f32 = 0.75 * PI;
const SWEEP: f32 = 1.5 * PI;

/// The instance's modulation engine plus the names of its parameters.
#[derive(Clone)]
pub struct ModUi {
    pub mods: Arc<Mods>,
    /// (parameter, id, display name)
    ids: Arc<Vec<(ParamPtr, String, String)>>,
}

fn key() -> Id {
    Id::new("topology_mod_ui")
}
fn panel_key() -> Id {
    Id::new("topology_mod_panel")
}

impl ModUi {
    pub fn new(mods: Arc<Mods>, params: &dyn Params) -> Self {
        // SAFETY: the pointers come from `params`, which the plugin keeps alive for its lifetime
        let ids = params.param_map().into_iter().map(|(id, ptr, _)| (ptr, id, unsafe { ptr.name() }.to_string())).collect();
        Self { mods, ids: Arc::new(ids) }
    }
    /// Make this instance's modulation available to the dials drawn this frame.
    pub fn install(&self, ctx: &egui::Context) {
        ctx.data_mut(|d| d.insert_temp(key(), self.clone()));
    }
    pub fn get(ctx: &egui::Context) -> Option<ModUi> {
        ctx.data(|d| d.get_temp(key()))
    }
    /// Developer aid for screenshots and tests (environment variable `IJ_MODS_DEMO`, like
    /// Spacemaker's `IJ_TAP_PICK`): link the first dial to the first live source, humanize the
    /// second, and with `panel` open Manage links.
    pub fn demo(&self, ctx: &egui::Context, panel: bool) {
        let ids: Vec<&str> = self.ids.iter().map(|e| e.1.as_str()).filter(|i| self.mods.can_modulate(i)).collect();
        if let Some(a) = ids.first() {
            if let Some(src) = self.mods.sources().into_iter().next() {
                self.mods.add_link(a, src.id, src.tap, &src.name);
            }
            if panel {
                ctx.data_mut(|d| d.insert_temp(panel_key(), a.to_string()));
            }
        }
        if let Some(b) = ids.get(1) {
            self.mods.set_humanize(b, Some(0.2));
        }
    }
    fn id_of(&self, ptr: ParamPtr) -> Option<(&str, &str)> {
        self.ids.iter().find(|e| e.0 == ptr).map(|e| (e.1.as_str(), e.2.as_str()))
    }
    fn name_of<'a>(&'a self, id: &'a str) -> &'a str {
        self.ids.iter().find(|e| e.1 == id).map(|e| e.2.as_str()).unwrap_or(id)
    }

    /// Everything a dial adds for modulation. `c` is the dial centre, `s` its unit scale (see
    /// `Knob::show`), `norm` the base position.
    pub fn dial(&self, ui: &mut Ui, resp: &Response, ptr: ParamPtr, c: Pos2, s: f32, norm: f32) {
        let Some((id, _)) = self.id_of(ptr) else { return };
        if !self.mods.can_modulate(id) {
            return;
        }
        let routes = self.mods.routes_for(id);
        if !routes.is_empty() {
            self.draw(ui, resp, ptr, id, &routes, c, s, norm);
        }
        let has_links = routes.iter().any(|r| matches!(r.kind, RouteKind::Link(_)));
        resp.context_menu(|ui| self.menu(ui, id, &routes, has_links));
    }

    fn draw(&self, ui: &mut Ui, resp: &Response, ptr: ParamPtr, id: &str, routes: &[Route], c: Pos2, s: f32, norm: f32) {
        let p = ui.painter();
        let at = |n: f32, r: f32| {
            let a = START + SWEEP * n.clamp(0.0, 1.0);
            pos2(c.x + r * a.cos(), c.y + r * a.sin())
        };
        // how far the routes can move the dial, and where they hold it now
        let (lo, hi) = self.mods.span_of(id);
        let (a0, a1) = (START + SWEEP * (norm + lo).clamp(0.0, 1.0), START + SWEEP * (norm + hi).clamp(0.0, 1.0));
        let r = 32.5 * s;
        if a1 - a0 > 1e-3 {
            let n = (((a1 - a0) / (PI / 60.0)).ceil() as usize).max(2);
            let pts: Vec<Pos2> = (0..=n).map(|i| a0 + (a1 - a0) * i as f32 / n as f32).map(|a| pos2(c.x + r * a.cos(), c.y + r * a.sin())).collect();
            p.add(egui::Shape::line(pts, Stroke::new(1.5_f32, AUTOMATION)));
        }
        p.circle_filled(at(norm + self.mods.offset_of(ptr), r), 2.5, TEXT);

        // depth bar in the open bottom of the scale: drag it to set how far the first route reaches
        let first = &routes[0];
        let bar = Rect::from_center_size(pos2(c.x, c.y + 47.0 * s), vec2(40.0, 6.0));
        let bresp = ui.interact(bar.expand2(vec2(2.0, 5.0)), resp.id.with("mod_depth"), Sense::click_and_drag());
        let humanize = matches!(first.kind, RouteKind::Humanize(_));
        if bresp.dragged() {
            let fine = if ui.input(|i| i.modifiers.shift) { 0.1 } else { 1.0 };
            let d = first.depth + bresp.drag_delta().x / 20.0 * fine * if humanize { 0.5 } else { 1.0 };
            let d = if humanize { d.clamp(0.0, 1.0) } else { d.clamp(-1.0, 1.0) };
            self.mods.update(first.id, |r| r.depth = d);
        }
        if bresp.double_clicked() {
            self.mods.update(first.id, |r| r.depth = if humanize { 0.1 } else { crate::mods::DEFAULT_LINK_DEPTH });
        }
        let p = ui.painter();
        p.rect_filled(bar, CornerRadius::same(1), BG_DEEP);
        p.rect_stroke(bar, CornerRadius::same(1), Stroke::new(1.0_f32, if bresp.hovered() || bresp.dragged() { AUTOMATION } else { EDGE }), egui::StrokeKind::Outside);
        let mid = if humanize { bar.left() } else { bar.center().x };
        let end = if humanize { bar.left() + bar.width() * first.depth.clamp(0.0, 1.0) } else { bar.center().x + bar.width() * 0.5 * first.depth.clamp(-1.0, 1.0) };
        p.rect_filled(Rect::from_min_max(pos2(mid.min(end), bar.top()), pos2(mid.max(end), bar.bottom())), CornerRadius::ZERO, AUTOMATION);
        if !humanize {
            p.vline(bar.center().x, bar.y_range(), Stroke::new(1.0_f32, MUTED));
        }
        let what = match &first.kind {
            RouteKind::Link(l) => format!("{}: depth {}", l.source_name, pct(first.depth, true)),
            RouteKind::Humanize(_) => format!("Humanize: {}", pct(first.depth, false)),
        };
        let more = if routes.len() > 1 { format!(" (+{} more)", routes.len() - 1) } else { String::new() };
        bresp.on_hover_text(format!("{what}{more}. Drag to change, double-click to reset. Right-click the dial for more."));
    }

    fn menu(&self, ui: &mut Ui, id: &str, routes: &[Route], has_links: bool) {
        ui.set_min_width(230.0);
        ui.menu_button("Link to Topology instance", |ui| {
            ui.set_min_width(220.0);
            let sources = self.mods.sources();
            if sources.is_empty() {
                ui.label(egui::RichText::new("No Topology plugins are publishing audio yet").color(MUTED));
            }
            for src in sources {
                let label = if src.is_self { format!("{} (this instance)", src.name) } else { src.name.clone() };
                if ui.button(label).clicked() {
                    self.mods.add_link(id, src.id, src.tap, &src.name);
                    ui.close_menu();
                }
            }
        });
        ui.menu_button("Humanize", |ui| {
            ui.set_min_width(BAR_LABEL + BAR_W + 8.0);
            let cur = routes.iter().find(|r| matches!(r.kind, RouteKind::Humanize(_)));
            let mut amount = cur.map(|r| r.depth).unwrap_or(0.0) * 100.0;
            if hbar(ui, "Amount", &mut amount, (0.0, 100.0), 10.0, false, false, |v| format!("{v:.0} %")) {
                self.mods.set_humanize(id, if amount < 0.5 { None } else { Some(amount / 100.0) });
            }
            if let Some(r) = cur {
                if let RouteKind::Humanize(h) = &r.kind {
                    let (mut rate, mut smooth) = (h.rate_hz, h.smooth * 100.0);
                    if hbar(ui, "Rate", &mut rate, (0.05, 20.0), 2.0, false, true, |v| format!("{v:.2} Hz")) {
                        self.mods.update(r.id, |r| {
                            if let RouteKind::Humanize(h) = &mut r.kind {
                                h.rate_hz = rate;
                            }
                        });
                    }
                    if hbar(ui, "Smooth", &mut smooth, (0.0, 100.0), 70.0, false, false, |v| format!("{v:.0} %")) {
                        self.mods.update(r.id, |r| {
                            if let RouteKind::Humanize(h) = &mut r.kind {
                                h.smooth = smooth / 100.0;
                            }
                        });
                    }
                }
                if ui.button("Turn humanize off").clicked() {
                    self.mods.set_humanize(id, None);
                    ui.close_menu();
                }
            }
        });
        if has_links {
            ui.separator();
            if ui.button("Manage links\u{2026}").clicked() {
                ui.ctx().data_mut(|d| d.insert_temp(panel_key(), id.to_string()));
                ui.close_menu();
            }
            if ui.button("Clear links").clicked() {
                self.mods.clear_links(id);
                ui.close_menu();
            }
        }
    }

    /// The Manage links panel, when one is open. Call once per frame after the window is drawn.
    pub fn panel(&self, ctx: &egui::Context) {
        let Some(id) = ctx.data(|d| d.get_temp::<String>(panel_key())) else { return };
        let routes = self.mods.routes_for(&id);
        let mut open = !routes.is_empty();
        let frame = egui::Frame::new().fill(PANEL).stroke(Stroke::new(1.0_f32, EDGE)).corner_radius(CornerRadius::same(R_PANEL)).inner_margin(egui::Margin::same(14));
        egui::Window::new("topology_links").title_bar(false).resizable(false).collapsible(false).frame(frame).anchor(Align2::CENTER_CENTER, vec2(0.0, 0.0)).show(ctx, |ui| {
            ui.spacing_mut().item_spacing = vec2(8.0, 6.0);
            ui.horizontal(|ui| {
                let g = spaced(ui, &format!("LINKS \u{00b7} {}", self.name_of(&id).to_uppercase()), label_font(), TEXT, 0.1);
                let (r, _) = ui.allocate_exact_size(g.size(), Sense::hover());
                ui.painter().galley(r.min, g, TEXT);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if text_button(ui, "Close").clicked() {
                        open = false;
                    }
                });
            });
            ui.add_space(2.0);
            egui::ScrollArea::vertical().max_height(380.0).show(ui, |ui| {
                for r in &routes {
                    self.route(ui, r);
                }
            });
        });
        if !open {
            ctx.data_mut(|d| d.remove::<String>(panel_key()));
        }
    }

    fn route(&self, ui: &mut Ui, r: &Route) {
        let m = &self.mods;
        let (rule, _) = ui.allocate_exact_size(vec2(2.0 * (BAR_LABEL + BAR_W) + 16.0, 1.0), Sense::hover());
        ui.painter().hline(rule.x_range(), rule.center().y, Stroke::new(1.0_f32, EDGE));
        ui.horizontal(|ui| {
            let (status, col) = match (&r.kind, m.status(r.id)) {
                (RouteKind::Humanize(_), _) => ("Random", AUTOMATION),
                (_, RouteStatus::Live) => ("Live", SIGNAL),
                (_, RouteStatus::Waiting) => ("Source not found", WARNING),
                (_, RouteStatus::Stale) => ("Source silent", MUTED),
                (_, RouteStatus::RateMismatch) => ("Sample rates differ", WARNING),
                (_, RouteStatus::Off) => ("Off", MUTED),
            };
            let (dot, _) = ui.allocate_exact_size(vec2(8.0, 14.0), Sense::hover());
            ui.painter().circle_filled(dot.center(), 3.5, col);
            let name = match &r.kind {
                RouteKind::Link(l) => l.source_name.clone(),
                RouteKind::Humanize(_) => "Humanize".to_string(),
            };
            ui.label(egui::RichText::new(name).font(egui::FontId::new(13.0, medium())).color(TEXT));
            ui.label(egui::RichText::new(status).font(num_font(10.0)).color(col));
            // live value of the route
            let (lr, _) = ui.allocate_exact_size(vec2(90.0, 6.0), Sense::hover());
            ui.painter().rect_filled(lr, CornerRadius::ZERO, BG_DEEP);
            let lv = m.level(r.id);
            let (a, b) = if matches!(r.kind, RouteKind::Humanize(_)) { (lr.center().x, lr.center().x + lr.width() * 0.5 * lv.clamp(-1.0, 1.0)) } else { (lr.left(), lr.left() + lr.width() * lv.clamp(0.0, 1.0)) };
            ui.painter().rect_filled(Rect::from_min_max(pos2(a.min(b), lr.top()), pos2(a.max(b), lr.bottom())), CornerRadius::ZERO, AUTOMATION);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if text_button(ui, "Remove").clicked() {
                    m.remove(r.id);
                }
                if text_button(ui, if r.enabled { "On" } else { "Off" }).clicked() {
                    let on = !r.enabled;
                    m.update(r.id, |r| r.enabled = on);
                }
            });
        });
        let id = r.id;
        match &r.kind {
            RouteKind::Link(l) => {
                let (mut depth, mut sens, mut floor, mut ceil) = (r.depth * 100.0, l.sensitivity_db, l.floor_db, l.ceiling_db);
                let (mut att, mut rel, mut curve, mut hp) = (l.attack_ms, l.release_ms, l.curve * 100.0, l.hp_hz);
                let mut lp = if l.lp_hz <= 0.0 { 20_000.0 } else { l.lp_hz };
                let link = |f: &dyn Fn(&mut crate::mods::LinkRoute)| {
                    m.update(id, |r| {
                        if let RouteKind::Link(l) = &mut r.kind {
                            f(l)
                        }
                    })
                };
                egui::Grid::new(ui.id().with(("route", id.0))).num_columns(2).spacing(vec2(16.0, 5.0)).show(ui, |ui| {
                    if hbar(ui, "Depth", &mut depth, (-100.0, 100.0), 25.0, true, false, |v| pct(v / 100.0, true)) {
                        m.update(id, |r| r.depth = depth / 100.0);
                    }
                    if hbar(ui, "Sensitivity", &mut sens, (-24.0, 24.0), 0.0, true, false, |v| db(v, true)) {
                        link(&|l| l.sensitivity_db = sens);
                    }
                    ui.end_row();
                    if hbar(ui, "Floor", &mut floor, (-90.0, -7.0), -48.0, false, false, |v| db(v, false)) {
                        link(&|l| l.floor_db = floor);
                    }
                    if hbar(ui, "Ceiling", &mut ceil, (-60.0, 0.0), -6.0, false, false, |v| db(v, false)) {
                        link(&|l| l.ceiling_db = ceil);
                    }
                    ui.end_row();
                    if hbar(ui, "Attack", &mut att, (0.1, 200.0), 5.0, false, true, |v| format!("{v:.1} ms")) {
                        link(&|l| l.attack_ms = att);
                    }
                    if hbar(ui, "Release", &mut rel, (5.0, 2000.0), 120.0, false, true, |v| format!("{v:.0} ms")) {
                        link(&|l| l.release_ms = rel);
                    }
                    ui.end_row();
                    if hbar(ui, "Listen above", &mut hp, (0.0, 2000.0), 0.0, false, false, |v| if v < 20.0 { "Off".into() } else { format!("{v:.0} Hz") }) {
                        link(&|l| l.hp_hz = if hp < 20.0 { 0.0 } else { hp });
                    }
                    if hbar(ui, "Listen below", &mut lp, (200.0, 20_000.0), 20_000.0, false, true, |v| if v >= 19_500.0 { "Off".into() } else { format!("{v:.0} Hz") }) {
                        link(&|l| l.lp_hz = if lp >= 19_500.0 { 0.0 } else { lp });
                    }
                    ui.end_row();
                    if hbar(ui, "Curve", &mut curve, (-100.0, 100.0), 0.0, true, false, |v| pct(v / 100.0, true)) {
                        link(&|l| l.curve = curve / 100.0);
                    }
                    ui.horizontal(|ui| {
                        let (lr, _) = ui.allocate_exact_size(vec2(BAR_LABEL, 20.0), Sense::hover());
                        let g = spaced(ui, "DIRECTION", label_font(), MUTED, 0.1);
                        ui.painter().galley(pos2(lr.left(), lr.center().y - g.size().y * 0.5), g, MUTED);
                        let inv = l.invert;
                        if text_button(ui, if inv { "Louder source lowers the dial" } else { "Louder source raises the dial" }).clicked() {
                            link(&|l| l.invert = !inv);
                        }
                    });
                    ui.end_row();
                });
            }
            RouteKind::Humanize(h) => {
                let (mut amount, mut rate, mut smooth) = (r.depth * 100.0, h.rate_hz, h.smooth * 100.0);
                egui::Grid::new(ui.id().with(("route", id.0))).num_columns(2).spacing(vec2(16.0, 5.0)).show(ui, |ui| {
                    if hbar(ui, "Amount", &mut amount, (0.0, 100.0), 10.0, false, false, |v| format!("{v:.0} %")) {
                        m.update(id, |r| r.depth = amount / 100.0);
                    }
                    if hbar(ui, "Rate", &mut rate, (0.05, 20.0), 2.0, false, true, |v| format!("{v:.2} Hz")) {
                        m.update(id, |r| {
                            if let RouteKind::Humanize(h) = &mut r.kind {
                                h.rate_hz = rate
                            }
                        });
                    }
                    ui.end_row();
                    if hbar(ui, "Smooth", &mut smooth, (0.0, 100.0), 70.0, false, false, |v| format!("{v:.0} %")) {
                        m.update(id, |r| {
                            if let RouteKind::Humanize(h) = &mut r.kind {
                                h.smooth = smooth / 100.0
                            }
                        });
                    }
                    ui.end_row();
                });
            }
        }
        ui.add_space(4.0);
    }
}

/// The Topology Link panel under the header chip: what this instance is, whether a hub is
/// connected, the audio it offers to other plugins and what its dials follow. `chip` is the
/// rectangle [`crate::bench::header`] returned; call every frame after the header.
pub fn link_panel(ui: &mut Ui, chip: Rect, product: &str, linked: bool, instance_id: &str, mods: Option<&ModUi>) {
    let key = Id::new("topology_link_panel");
    let resp = ui.interact(chip, key.with("chip"), Sense::click()).on_hover_text("Topology Link: click for this instance's details");
    let mut open: bool = ui.ctx().data(|d| d.get_temp(key)).unwrap_or(false);
    if resp.clicked() {
        open = !open;
    }
    if open {
        let frame = egui::Frame::new().fill(PANEL).stroke(Stroke::new(1.0_f32, EDGE)).corner_radius(CornerRadius::same(R_PANEL)).inner_margin(egui::Margin::same(14));
        let width = 300.0;
        egui::Area::new(key.with("area")).order(egui::Order::Foreground).fixed_pos(pos2(chip.right() - width - 28.0, chip.bottom() + 8.0)).show(ui.ctx(), |ui| {
            frame.show(ui, |ui| {
                ui.set_width(width);
                ui.spacing_mut().item_spacing = vec2(8.0, 7.0);
                let row = |ui: &mut Ui, k: &str, v: &str, col: Color32| {
                    ui.horizontal(|ui| {
                        let g = spaced(ui, &k.to_uppercase(), label_font(), MUTED, 0.1);
                        let (r, _) = ui.allocate_exact_size(vec2(84.0, g.size().y), Sense::hover());
                        ui.painter().galley(r.min, g, MUTED);
                        ui.label(egui::RichText::new(v).font(num_font(11.0)).color(col));
                    });
                };
                let g = spaced(ui, "TOPOLOGY LINK", label_font(), TEXT, 0.1);
                let (r, _) = ui.allocate_exact_size(g.size(), Sense::hover());
                ui.painter().galley(r.min, g, TEXT);
                if linked {
                    row(ui, "State", "Connected to a hub", SIGNAL);
                } else {
                    row(ui, "State", "Standalone (no hub running)", TEXT);
                }
                let short: String = instance_id.chars().take(8).collect();
                row(ui, "Instance", &format!("{product} · {short}"), TEXT);
                if let Some(mu) = mods {
                    let own: Vec<String> = mu.mods.sources().into_iter().filter(|s| s.is_self).map(|s| s.name).collect();
                    row(ui, "Offers", &if own.is_empty() { "No audio taps (not processing yet)".to_string() } else { own.join(", ") }, TEXT);
                    let routes = mu.mods.routes();
                    let links = routes.iter().filter(|r| matches!(r.kind, RouteKind::Link(_))).count();
                    let hums = routes.len() - links;
                    row(ui, "Follows", &format!("{links} dial link{}, {hums} humanized", if links == 1 { "" } else { "s" }), if routes.is_empty() { MUTED } else { AUTOMATION });
                }
                ui.label(egui::RichText::new("Right-click any dial to link it to another Topology plugin.").font(egui::FontId::new(11.0, egui::FontFamily::Proportional)).color(MUTED));
                if text_button(ui, "Close").clicked() {
                    open = false;
                }
            });
        });
    }
    ui.ctx().data_mut(|d| d.insert_temp(key, open));
}

fn pct(v: f32, signed: bool) -> String {
    let n = (v * 100.0).round();
    if signed && n > 0.0 { format!("+{n:.0} %") } else { minus(&format!("{n:.0} %")) }
}
fn db(v: f32, signed: bool) -> String {
    if signed && v > 0.05 { format!("+{v:.1} dB") } else { minus(&format!("{v:.1} dB")) }
}

const BAR_LABEL: f32 = 104.0;
const BAR_W: f32 = 170.0;

/// A labelled value bar: drag sideways to change, Shift for fine, double-click for the default.
/// The number is the control (the Readout idea): caps label, carbon track, accent fill, mono value.
#[allow(clippy::too_many_arguments)]
pub fn hbar(ui: &mut Ui, label: &str, v: &mut f32, range: (f32, f32), default: f32, bipolar: bool, log: bool, text: impl Fn(f32) -> String) -> bool {
    let (rect, resp) = ui.allocate_exact_size(vec2(BAR_LABEL + BAR_W, 20.0), Sense::click_and_drag());
    let bar = Rect::from_min_size(pos2(rect.left() + BAR_LABEL, rect.top()), vec2(BAR_W, 20.0));
    let to_t = |x: f32| if log { (x.max(range.0) / range.0).ln() / (range.1 / range.0).ln() } else { (x - range.0) / (range.1 - range.0) };
    let from_t = |t: f32| if log { range.0 * (range.1 / range.0).powf(t) } else { range.0 + t * (range.1 - range.0) };
    let mut changed = false;
    if resp.dragged() {
        let fine = if ui.input(|i| i.modifiers.shift) { 0.1 } else { 1.0 };
        *v = from_t((to_t(*v) + resp.drag_delta().x / BAR_W * fine).clamp(0.0, 1.0));
        changed = resp.drag_delta().x != 0.0;
    }
    if resp.double_clicked() {
        *v = default;
        changed = true;
    }
    let p = ui.painter();
    let g = spaced(ui, &label.to_uppercase(), label_font(), MUTED, 0.1);
    p.galley(pos2(rect.left(), rect.center().y - g.size().y * 0.5), g, MUTED);
    let hot = resp.hovered() || resp.dragged();
    p.rect_filled(bar, CornerRadius::same(R_CONTROL), BG_DEEP);
    let t = to_t(*v).clamp(0.0, 1.0);
    let x = bar.left() + 1.0 + t * (bar.width() - 2.0);
    let x0 = if bipolar { bar.left() + 1.0 + to_t(0.0).clamp(0.0, 1.0) * (bar.width() - 2.0) } else { bar.left() + 1.0 };
    let acc = accent(ui.ctx());
    p.rect_filled(Rect::from_min_max(pos2(x0.min(x), bar.top() + 1.0), pos2(x0.max(x), bar.bottom() - 1.0)), CornerRadius::ZERO, tint(acc, 46));
    p.vline(x, bar.top() + 1.0..=bar.bottom() - 1.0, Stroke::new(2.0_f32, if hot { TEXT } else { acc }));
    p.rect_stroke(bar, CornerRadius::same(R_CONTROL), Stroke::new(1.0_f32, if hot { MUTED } else { EDGE }), egui::StrokeKind::Inside);
    p.text(pos2(bar.right() - 7.0, bar.center().y), Align2::RIGHT_CENTER, text(*v), num_font(11.0), TEXT);
    changed
}

/// A flat text button in the kit's look.
pub fn text_button(ui: &mut Ui, text: &str) -> Response {
    let g = ui.fonts(|f| f.layout_no_wrap(text.to_string(), egui::FontId::new(11.5, medium()), TEXT));
    let (r, resp) = ui.allocate_exact_size(g.size() + vec2(16.0, 8.0), Sense::click());
    let p = ui.painter();
    p.rect_filled(r, CornerRadius::same(R_CONTROL), if resp.hovered() { RAISED_HI } else { RAISED });
    p.rect_stroke(r, CornerRadius::same(R_CONTROL), Stroke::new(1.0_f32, EDGE), egui::StrokeKind::Inside);
    p.galley(r.center() - g.size() * 0.5, g, TEXT);
    resp
}
