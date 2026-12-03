//! Topology Audio / Graphite look for the launcher (topology-brand/brand/tokens.json): near-black
//! canvas, graphite panels, fine borders, one muted mint accent, 4 and 2 px corners, no glows,
//! gradients or shadows. The values are copied from `crates/ij-ui/src/theme.rs` (that crate
//! depends on nih-plug, which the launcher does not need).
use eframe::egui::{
    self,
    text::{LayoutJob, TextWrapping},
    vec2, Color32, CornerRadius, CursorIcon, FontData, FontDefinitions, FontFamily, FontId, Galley, Painter, Pos2,
    Rect, Sense, Shape, Stroke, StrokeKind, TextFormat, Ui,
};
use std::sync::Arc;

const fn rgb(c: u32) -> Color32 {
    Color32::from_rgb((c >> 16) as u8, (c >> 8) as u8, c as u8)
}

pub const BG: Color32 = rgb(0x141719);
pub const BG_DEEP: Color32 = rgb(0x101214);
pub const PANEL: Color32 = rgb(0x1d2124);
/// a row under the pointer: between panel and raised
pub const PANEL_HOVER: Color32 = rgb(0x22272b);
/// buttons sit one step above the panel so they read as pressable on it
pub const RAISED: Color32 = rgb(0x2a3035);
pub const RAISED_HI: Color32 = rgb(0x343b40);
pub const EDGE: Color32 = rgb(0x343b40);
pub const TEXT: Color32 = rgb(0xe8edef);
pub const MUTED: Color32 = rgb(0x89969f);
pub const FAINT: Color32 = rgb(0x66727b);
/// the brand accent (tokens.json "signal"): the one primary button, lamps, progress
pub const SIGNAL: Color32 = rgb(0x85c8b3);
pub const SIGNAL_HI: Color32 = rgb(0xa9dbcb);
pub const CLIP: Color32 = rgb(0xde7777);

pub const PAD: f32 = 24.0;
pub const R_PANEL: u8 = 4;
pub const R_CONTROL: u8 = 2;

/// A flat line of the given width (egui's own constructor is generic over the width type).
pub fn line(width: f32, color: Color32) -> Stroke {
    Stroke { width, color }
}

/// Inter's ascent as a fraction of the font size (baseline = top of the text row + this).
const ASCENT: f32 = 0.96875;

pub fn regular(size: f32) -> FontId {
    FontId::new(size, FontFamily::Proportional)
}
pub fn medium(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("inter-medium".into()))
}
/// Product and window names: Space Grotesk.
pub fn display(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("space-grotesk".into()))
}
/// Versions, counts and other numbers: IBM Plex Mono.
pub fn mono(size: f32) -> FontId {
    FontId::new(size, FontFamily::Monospace)
}
/// 10.5 px uppercase labels, used with `LABEL_TRACKING`
pub fn label() -> FontId {
    medium(10.5)
}
pub const LABEL_TRACKING: f32 = 0.08;

/// Fonts and base visuals: the three faces of the plugin UI kit (Inter, Space Grotesk, IBM Plex Mono).
pub fn install(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::empty();
    fonts.font_data.insert(
        "inter".into(),
        Arc::new(FontData::from_static(include_bytes!("../../ij-ui/assets/Inter-Regular.ttf"))),
    );
    fonts.font_data.insert(
        "inter-medium".into(),
        Arc::new(FontData::from_static(include_bytes!("../../ij-ui/assets/Inter-Medium.ttf"))),
    );
    fonts.font_data.insert("space-grotesk".into(), Arc::new(FontData::from_static(include_bytes!("../../ij-ui/assets/SpaceGrotesk-Bold.ttf"))));
    fonts.font_data.insert("plex-mono".into(), Arc::new(FontData::from_static(include_bytes!("../../ij-ui/assets/IBMPlexMono-Regular.ttf"))));
    fonts.families.insert(FontFamily::Proportional, vec!["inter".into()]);
    fonts.families.insert(FontFamily::Monospace, vec!["plex-mono".into(), "inter".into()]);
    fonts.families.insert(FontFamily::Name("space-grotesk".into()), vec!["space-grotesk".into(), "inter".into()]);
    fonts.families.insert(FontFamily::Name("inter-medium".into()), vec!["inter-medium".into(), "inter".into()]);
    ctx.set_fonts(fonts);
    ctx.style_mut(|s| {
        s.visuals = egui::Visuals::dark();
        s.visuals.panel_fill = BG;
        s.visuals.window_fill = PANEL;
        s.visuals.override_text_color = Some(TEXT);
    });
}

/// The seven-node topology mark (brand/logo.svg, 90 x 90 view box) drawn into a square, with the
/// strokes and nodes held at a legible minimum at small sizes, as in the plugin headers.
pub fn mark(p: &Painter, rect: Rect, col: Color32) {
    let k = rect.width().min(rect.height()) / 90.0;
    let at = |x: f32, y: f32| Pos2::new(rect.left() + x * k, rect.top() + y * k);
    let stroke = line((2.8 * k).max(1.25), col);
    for path in [&[(10.0, 10.0), (45.0, 10.0), (80.0, 45.0), (45.0, 45.0), (10.0, 80.0)][..], &[(80.0, 10.0), (45.0, 45.0), (80.0, 80.0)][..]] {
        p.add(Shape::line(path.iter().map(|&(x, y)| at(x, y)).collect(), stroke));
    }
    let r = (4.5 * k).max(2.0);
    for (x, y) in [(10.0, 10.0), (45.0, 10.0), (80.0, 10.0), (45.0, 45.0), (80.0, 45.0), (10.0, 80.0), (80.0, 80.0)] {
        p.circle_filled(at(x, y), r, col);
    }
}

/// One line of text; `tracking` is extra letter spacing as a fraction of the font size.
pub fn text(ui: &Ui, s: &str, font: FontId, color: Color32, tracking: f32) -> Arc<Galley> {
    let mut job = LayoutJob::default();
    let extra_letter_spacing = font.size * tracking;
    job.append(s, 0.0, TextFormat { font_id: font, color, extra_letter_spacing, ..Default::default() });
    ui.fonts(|f| f.layout_job(job))
}

/// One line of text cut with an ellipsis when it is wider than `max_width`.
pub fn text_fit(ui: &Ui, s: &str, font: FontId, color: Color32, max_width: f32) -> Arc<Galley> {
    let mut job = LayoutJob::default();
    job.append(s, 0.0, TextFormat { font_id: font, color, ..Default::default() });
    job.wrap = TextWrapping { max_width, max_rows: 1, break_anywhere: true, overflow_character: Some('…') };
    ui.fonts(|f| f.layout_job(job))
}

/// Shorten a path from the middle ("C:\Users\…\Temp\VST3") until it fits.
pub fn elide_middle(ui: &Ui, s: &str, font: &FontId, max_width: f32) -> String {
    let width = |t: &str| ui.fonts(|f| f.layout_no_wrap(t.to_string(), font.clone(), Color32::WHITE)).size().x;
    if width(s) <= max_width {
        return s.to_string();
    }
    let chars: Vec<char> = s.chars().collect();
    let mut keep = chars.len().saturating_sub(2);
    while keep > 8 {
        let head = keep / 3;
        let tail = keep - head;
        let short: String =
            chars[..head].iter().chain(['…'].iter()).chain(chars[chars.len() - tail..].iter()).collect();
        if width(&short) <= max_width {
            return short;
        }
        keep -= 2;
    }
    s.to_string()
}

/// Paint with the left edge at `x`, vertically centred on `cy`. Returns the right edge.
pub fn put(p: &Painter, x: f32, cy: f32, g: Arc<Galley>) -> f32 {
    let size = g.size();
    p.galley(Pos2::new(x, cy - size.y * 0.5), g, TEXT);
    x + size.x
}

/// Paint centred in `rect`.
pub fn put_center(p: &Painter, rect: Rect, g: Arc<Galley>) {
    let size = g.size();
    p.galley(rect.center() - size * 0.5, g, TEXT);
}

/// Paint with the text baseline on `baseline` (for lines that mix font sizes). Returns the right edge.
pub fn put_baseline(p: &Painter, x: f32, baseline: f32, g: Arc<Galley>, font_size: f32) -> f32 {
    let w = g.size().x;
    p.galley(Pos2::new(x, baseline - ASCENT * font_size), g, TEXT);
    x + w
}

// ---------- controls ----------

#[derive(Clone, Copy, PartialEq)]
pub enum Pill {
    /// the one accent button
    Primary,
    /// raised grey
    Secondary,
    /// outline only
    Ghost,
}

pub const PILL_H: f32 = 36.0;

pub fn pill_width(ui: &Ui, label: &str) -> f32 {
    (text(ui, label, medium(13.0), TEXT, 0.0).size().x + 44.0).round()
}

/// The smaller pill used in the header (28 px high, 12 px text).
pub const SMALL_PILL_H: f32 = 28.0;
pub fn small_pill_width(ui: &Ui, label: &str) -> f32 {
    (text(ui, label, medium(12.0), TEXT, 0.0).size().x + 30.0).round()
}
pub fn small_pill(ui: &mut Ui, rect: Rect, label: &str, kind: Pill, enabled: bool) -> bool {
    pill_sized(ui, rect, label, kind, enabled, 12.0)
}

/// A flat button with the kit's 2 px corners. Returns true when clicked.
pub fn pill(ui: &mut Ui, rect: Rect, label: &str, kind: Pill, enabled: bool) -> bool {
    pill_sized(ui, rect, label, kind, enabled, 13.0)
}

fn pill_sized(ui: &mut Ui, rect: Rect, label: &str, kind: Pill, enabled: bool, font_size: f32) -> bool {
    let resp = ui.interact(rect, ui.id().with(("pill", label)), if enabled { Sense::click() } else { Sense::hover() });
    let hot = enabled && resp.hovered();
    let (fill, stroke, fg) = match (kind, enabled) {
        (Pill::Primary, true) => (if hot { SIGNAL_HI } else { SIGNAL }, Stroke::NONE, BG_DEEP),
        (Pill::Primary, false) => (RAISED, Stroke::NONE, FAINT),
        (Pill::Secondary, true) => (if hot { RAISED_HI } else { RAISED }, Stroke::NONE, TEXT),
        (Pill::Secondary, false) => (PANEL, Stroke::NONE, FAINT),
        (Pill::Ghost, true) => {
            (Color32::TRANSPARENT, line(1.0, if hot { MUTED } else { FAINT }), if hot { TEXT } else { MUTED })
        }
        (Pill::Ghost, false) => (Color32::TRANSPARENT, line(1.0, EDGE), FAINT),
    };
    let p = ui.painter();
    p.rect(rect, CornerRadius::same(R_CONTROL), fill, stroke, StrokeKind::Inside);
    put_center(p, rect, text(ui, label, medium(font_size), fg, 0.0));
    if hot {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    resp.clicked()
}

#[derive(Clone, Copy, PartialEq)]
pub enum Check {
    Off,
    On,
    /// some, not all (the select-all box)
    Partial,
}

/// A 16 px check box: recessed well, accent outline and tick when on.
pub fn checkbox(p: &Painter, c: Pos2, state: Check, hot: bool, enabled: bool) {
    let rect = Rect::from_center_size(c, vec2(16.0, 16.0));
    let accent = if enabled { SIGNAL } else { FAINT };
    let outline = match state {
        Check::Off if hot => MUTED,
        Check::Off => FAINT,
        _ => accent,
    };
    p.rect(rect, CornerRadius::same(R_CONTROL), BG_DEEP, line(1.0, outline), StrokeKind::Inside);
    let mark = line(1.8, accent);
    match state {
        Check::On => {
            let tick = vec![c + vec2(-3.6, 0.2), c + vec2(-1.1, 2.7), c + vec2(3.7, -2.6)];
            p.add(Shape::line(tick, mark));
        }
        Check::Partial => {
            p.line_segment([c + vec2(-3.5, 0.0), c + vec2(3.5, 0.0)], mark);
        }
        Check::Off => {}
    }
}

/// A small outlined tag ("VST3"); `lit` = present, otherwise just faint text.
pub fn chip(ui: &Ui, p: &Painter, rect: Rect, label: &str, lit: bool) {
    if lit {
        p.rect(rect, CornerRadius::same(R_CONTROL), Color32::TRANSPARENT, line(1.0, EDGE), StrokeKind::Inside);
    }
    let g = text(ui, label, medium(9.5), if lit { MUTED } else { FAINT }, 0.06);
    // the tracking adds space after the last letter too; shift by half of it to centre the word
    let nudge = vec2(9.5 * 0.06 * 0.5, 0.0);
    p.galley(rect.center() - g.size() * 0.5 + nudge, g, TEXT);
}
