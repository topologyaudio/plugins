//! IronJaw design tokens (design/DESIGN.md): flat matte grey with an orange accent tone.
use nih_plug_egui::egui::{
    self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Stroke, TextStyle,
};
use std::sync::Arc;

const fn rgb(c: u32) -> Color32 {
    Color32::from_rgb((c >> 16) as u8, (c >> 8) as u8, c as u8)
}

pub const BG: Color32 = rgb(0x1c1d20);
pub const BG_DEEP: Color32 = rgb(0x151618);
pub const PANEL: Color32 = rgb(0x26282c);
pub const RAISED: Color32 = rgb(0x34363b);
pub const RAISED_HI: Color32 = rgb(0x44474d);
pub const EDGE: Color32 = rgb(0x3a3c42);
pub const TEXT: Color32 = rgb(0xece8e2);
pub const MUTED: Color32 = rgb(0x8e8b86);
pub const FAINT: Color32 = rgb(0x5d5b58);
pub const ORANGE: Color32 = rgb(0xff7a1a);
pub const ORANGE_HI: Color32 = rgb(0xffa45c);
pub const CLIP: Color32 = rgb(0xff3b30);

/// orange at a given alpha (selection backgrounds)
pub fn glow(a: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(0xff, 0x7a, 0x1a, a)
}

pub const R_PANEL: u8 = 16;
pub const R_CONTROL: u8 = 10;
pub const PAD: f32 = 24.0;
pub const GAP: f32 = 18.0;
pub const KNOB_BIG: f32 = 88.0;
pub const KNOB: f32 = 60.0;

pub fn medium() -> FontFamily {
    FontFamily::Name("inter-medium".into())
}
pub fn label_font() -> FontId {
    FontId::new(10.5, medium())
}
pub fn value_font() -> FontId {
    FontId::new(13.0, medium())
}
pub fn title_font() -> FontId {
    FontId::new(20.0, medium())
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
    fonts.families.get_mut(&FontFamily::Proportional).unwrap().insert(0, "inter".into());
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
        v.selection.stroke = Stroke::new(1.0_f32, ORANGE);
        v.hyperlink_color = ORANGE;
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
            w.bg_stroke = Stroke::NONE;
            w.fg_stroke = Stroke::new(1.0_f32, TEXT);
        }
        v.widgets.noninteractive.bg_fill = PANEL;
        v.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, MUTED);
        v.widgets.hovered.bg_fill = RAISED_HI;
        v.widgets.active.fg_stroke = Stroke::new(1.0_f32, ORANGE);
    });
}
