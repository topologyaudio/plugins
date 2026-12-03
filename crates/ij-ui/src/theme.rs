//! Topology Audio / Graphite design tokens. Canonical values: `topology-brand/brand/tokens.json`
//! (design/DESIGN.md still describes the IronJaw look until it is rewritten). Near-black canvas, graphite panels, fine borders, neutral text
//! and one muted accent per product. Flat fills only: no glows, gradients or shadows.
use nih_plug_egui::egui::{
    self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Id, Stroke, TextStyle,
};
use std::sync::Arc;

const fn rgb(c: u32) -> Color32 {
    Color32::from_rgb((c >> 16) as u8, (c >> 8) as u8, c as u8)
}

// ---- tokens.json "color" ----
/// canvas: window background
pub const BG: Color32 = rgb(0x141719);
/// carbon: recessed wells, value fields, meter troughs
pub const BG_DEEP: Color32 = rgb(0x101214);
pub const PANEL: Color32 = rgb(0x1d2124);
pub const RAISED: Color32 = rgb(0x202529);
pub const EDGE: Color32 = rgb(0x343b40);
pub const TEXT: Color32 = rgb(0xe8edef);
pub const MUTED: Color32 = rgb(0x89969f);
/// signal: the brand accent (active / connected), and the accent of products without their own
pub const SIGNAL: Color32 = rgb(0x85c8b3);
/// analysis views (spectra, curves that are measurements)
pub const ANALYSIS: Color32 = rgb(0x78a9de);
pub const WARNING: Color32 = rgb(0xd7b36a);
/// clipping / over only
pub const CRITICAL: Color32 = rgb(0xde7777);
/// automation and remote ownership
pub const AUTOMATION: Color32 = rgb(0xb49bd9);

// ---- derived (not in tokens.json; kept next to the tokens they come from) ----
/// hover state of raised surfaces (raised, one step lighter)
pub const RAISED_HI: Color32 = rgb(0x2a3035);
/// tick marks, footer, disabled (muted, one step darker)
pub const FAINT: Color32 = rgb(0x66727b);
/// unlit meter segment
pub const UNLIT: Color32 = rgb(0x262b2f);
/// plot grid lines (BENCH.md): ordinary, minor, and decade or major
pub const GRID: Color32 = rgb(0x23292d);
pub const GRID_MINOR: Color32 = rgb(0x1c2125);
pub const GRID_MAJOR: Color32 = rgb(0x262c31);
/// Dial size in the Bench control strip (the square that holds the numbered scale).
pub const DIAL: f32 = 120.0;

/// Numbers, values and axis labels.
pub fn num_font(size: f32) -> FontId {
    FontId::new(size, mono())
}
/// The same text with a real minus sign in place of a hyphen.
pub fn minus(s: &str) -> String {
    s.replace('-', "\u{2212}")
}

// ---- names from the IronJaw kit, kept so plugins built on ij-ui compile unchanged ----
/// Old name of the accent. New code uses [`accent`] (the product's tone) or [`SIGNAL`].
pub const ORANGE: Color32 = SIGNAL;
pub const ORANGE_HI: Color32 = rgb(0xa9dbcb);
pub const CLIP: Color32 = CRITICAL;

/// A colour at a given strength over whatever is behind it (0 = invisible, 255 = solid).
/// Premultiplied by plain scaling: egui's `from_rgba_unmultiplied` premultiplies in linear light,
/// which makes a 12 % fill show at about 40 % on the dark Graphite surfaces.
pub fn tint(c: Color32, a: u8) -> Color32 {
    let k = a as u32;
    let m = |v: u8| ((v as u32 * k + 127) / 255) as u8;
    Color32::from_rgba_premultiplied(m(c.r()), m(c.g()), m(c.b()), a)
}

/// signal at a given alpha (selection backgrounds)
pub fn glow(a: u8) -> Color32 {
    tint(SIGNAL, a)
}

/// tokens.json "productAccents": one restrained tone per processor. Matched on the model name
/// with or without a brand prefix; anything else gets [`SIGNAL`].
pub fn product_accent(name: &str) -> Color32 {
    let n = name.to_ascii_lowercase();
    let n = n.trim_start_matches("ironjaw ").trim_start_matches("topology ");
    match n {
        "fet-76" => rgb(0xa6b7c7),
        "opto-2a" => rgb(0xd8c69c),
        "p-eq 1a" => rgb(0x8fb6ae),
        "tape 800" => rgb(0xcd9c70),
        "g-bus" => rgb(0x97a9bd),
        "2500" => rgb(0xb49b9a),
        _ => SIGNAL,
    }
}

fn accent_id() -> Id {
    Id::new("topology_accent")
}

/// Set the accent the shared controls draw values with (the editor frame does this every frame).
pub fn set_accent(ctx: &egui::Context, c: Color32) {
    ctx.data_mut(|d| d.insert_temp(accent_id(), c));
}

/// The current product accent ([`SIGNAL`] until an editor sets one).
pub fn accent(ctx: &egui::Context) -> Color32 {
    ctx.data(|d| d.get_temp(accent_id())).unwrap_or(SIGNAL)
}

/// Hover / drag state of an accent: 30 % of the way to the text colour.
pub fn accent_hi(c: Color32) -> Color32 {
    let mix = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32) * 0.3).round() as u8;
    Color32::from_rgb(mix(c.r(), TEXT.r()), mix(c.g(), TEXT.g()), mix(c.b(), TEXT.b()))
}

// ---- tokens.json "radius" and the 4 px grid ----
pub const R_PANEL: u8 = 4;
pub const R_CONTROL: u8 = 2;
pub const PAD: f32 = 24.0;
/// Plugin layouts were sized for 18; moving them onto the 4 px grid is part of the per-plugin pass.
pub const GAP: f32 = 18.0;
pub const KNOB_BIG: f32 = 88.0;
pub const KNOB: f32 = 60.0;

// ---- tokens.json "fonts" ----
// All three faces ship in assets/ with their SIL Open Font Licence texts: Inter (labels),
// Space Grotesk (product names) and IBM Plex Mono (every number, value and axis).
pub fn medium() -> FontFamily {
    FontFamily::Name("inter-medium".into())
}
/// Headings and product names: Space Grotesk.
pub fn display() -> FontFamily {
    FontFamily::Name("space-grotesk".into())
}
/// Medium weight of the measurement face, for large readouts.
pub fn mono_medium() -> FontFamily {
    FontFamily::Name("plex-mono-medium".into())
}
/// Measurements and parameter values.
pub fn mono() -> FontFamily {
    FontFamily::Monospace
}
pub fn label_font() -> FontId {
    FontId::new(10.5, medium())
}
pub fn value_font() -> FontId {
    FontId::new(12.0, mono())
}
pub fn title_font() -> FontId {
    FontId::new(20.0, display())
}

/// Install fonts and visuals. Call once from the editor's build callback.
pub fn apply(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    fonts.font_data.insert(
        "inter".into(),
        Arc::new(FontData::from_static(include_bytes!("../assets/Inter-Regular.ttf"))),
    );
    fonts.font_data.insert(
        "inter-medium".into(),
        Arc::new(FontData::from_static(include_bytes!("../assets/Inter-Medium.ttf"))),
    );
    fonts.font_data.insert("space-grotesk".into(), Arc::new(FontData::from_static(include_bytes!("../assets/SpaceGrotesk-Bold.ttf"))));
    fonts.font_data.insert("plex-mono".into(), Arc::new(FontData::from_static(include_bytes!("../assets/IBMPlexMono-Regular.ttf"))));
    fonts.font_data.insert("plex-mono-medium".into(), Arc::new(FontData::from_static(include_bytes!("../assets/IBMPlexMono-Medium.ttf"))));
    fonts.families.get_mut(&FontFamily::Proportional).unwrap().insert(0, "inter".into());
    // measurements: Plex Mono first, egui's own monospace after it for any glyph Plex lacks
    fonts.families.get_mut(&FontFamily::Monospace).unwrap().insert(0, "plex-mono".into());
    let fallback: Vec<String> = fonts.families[&FontFamily::Proportional].clone();
    let mut sg = vec!["space-grotesk".to_string()];
    sg.extend(fallback.iter().cloned());
    fonts.families.insert(display(), sg);
    let mut pm = vec!["plex-mono-medium".to_string(), "plex-mono".to_string()];
    pm.extend(fallback.iter().cloned());
    fonts.families.insert(mono_medium(), pm);
    let mut med = vec!["inter-medium".to_string()];
    med.extend(fonts.families[&FontFamily::Proportional].iter().skip(1).cloned());
    fonts.families.insert(medium(), med);
    ctx.set_fonts(fonts);

    ctx.style_mut(|s| {
        s.text_styles = [
            (TextStyle::Small, FontId::new(11.0, FontFamily::Proportional)),
            (TextStyle::Body, FontId::new(13.0, FontFamily::Proportional)),
            (TextStyle::Button, FontId::new(12.0, FontFamily::Proportional)),
            (TextStyle::Heading, title_font()),
            (TextStyle::Monospace, FontId::new(12.0, FontFamily::Monospace)),
        ]
        .into();
        s.spacing.item_spacing = egui::vec2(8.0, 8.0);
        s.interaction.tooltip_delay = 0.5;
        let v = &mut s.visuals;
        *v = egui::Visuals::dark();
        v.panel_fill = BG;
        v.window_fill = PANEL;
        v.extreme_bg_color = BG_DEEP;
        v.faint_bg_color = PANEL;
        v.override_text_color = Some(TEXT);
        v.selection.bg_fill = glow(60);
        v.selection.stroke = Stroke::new(1.0_f32, SIGNAL);
        v.hyperlink_color = SIGNAL;
        v.window_corner_radius = CornerRadius::same(R_PANEL);
        v.window_stroke = Stroke::new(1.0_f32, EDGE);
        v.popup_shadow = egui::Shadow::NONE;
        for w in [
            &mut v.widgets.noninteractive,
            &mut v.widgets.inactive,
            &mut v.widgets.hovered,
            &mut v.widgets.active,
            &mut v.widgets.open,
        ] {
            w.corner_radius = CornerRadius::same(R_CONTROL);
            w.bg_fill = RAISED;
            w.weak_bg_fill = RAISED;
            w.bg_stroke = Stroke::new(1.0_f32, EDGE);
            w.fg_stroke = Stroke::new(1.0_f32, TEXT);
        }
        v.widgets.noninteractive.bg_fill = PANEL;
        v.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, MUTED);
        v.widgets.hovered.bg_fill = RAISED_HI;
        v.widgets.active.fg_stroke = Stroke::new(1.0_f32, SIGNAL);
    });
}
