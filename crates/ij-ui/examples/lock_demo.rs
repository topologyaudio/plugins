//! Shows the premium lock overlay over a dummy editor, without a host and without a licence file.
//!
//!   cargo run -p ij-ui --example lock_demo -- missing|expired|invalid|soon|licensed
//!
//! "soon" is a licence with five days left (no overlay, the footer note instead). Used for
//! design/shots/lock-*.png (tools/shot.ps1 <exe> <out.png> 2 -AppArgs missing).
use ij_license::Status;
use ij_ui::{
    egui::{self, vec2},
    lock::{lock_overlay, renewal_note, LockInfo},
    theme,
};

const NAME: &str = "IronJaw Example";

struct Demo {
    status: Status,
}

impl eframe::App for Demo {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        egui::CentralPanel::default()
            .frame(egui::Frame::new().inner_margin(egui::Margin { left: 24, right: 24, top: 18, bottom: 34 }))
            .show(ctx, |ui| {
                let full = ctx.screen_rect();
                ij_ui::background(ui, full);
                // what a plugin editor does: its normal UI first ...
                let note = renewal_note(&self.status).unwrap_or_else(|| "A stand-in editor for the lock screen.".to_string());
                ij_ui::footer(ui, full, &note, "Topology Audio  ·  example  ·  topologyaudio.com");
                ij_ui::header(ui, NAME, "Premium plugin", |_| {});
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = theme::GAP;
                    for title in ["Pattern", "Groove", "Output"] {
                        ij_ui::section(ui, title, |ui| {
                            let (r, _) = ui.allocate_exact_size(vec2(170.0, 150.0), egui::Sense::hover());
                            // a few flat placeholders where the controls would be
                            for row in 0..4 {
                                for col in 0..6 {
                                    let cell = egui::Rect::from_min_size(
                                        r.min + vec2(col as f32 * 28.0, 8.0 + row as f32 * 34.0),
                                        vec2(22.0, 26.0),
                                    );
                                    let lit = (row * 5 + col * 3 + title.len()) % 4 == 0;
                                    ui.painter().rect_filled(cell, 5, if lit { theme::ORANGE } else { theme::RAISED });
                                }
                            }
                        });
                    }
                });
                // ... then the overlay, which only draws when the plugin is not licensed
                lock_overlay(ui, &self.status, LockInfo { plugin_name: NAME });
            });
    }
}

fn main() -> eframe::Result {
    let now = 1_800_000_000;
    let day = 86_400;
    let status = match std::env::args().nth(1).as_deref() {
        Some("expired") => Status::Expired { since: now - 3 * day },
        Some("invalid") => Status::Invalid,
        Some("soon") => Status::Licensed { until: now + 5 * day, days_left: 5 },
        Some("licensed") => Status::Licensed { until: now + 30 * day, days_left: 30 },
        _ => Status::Missing,
    };
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("IronJaw lock demo")
            .with_inner_size([720.0, 360.0])
            .with_resizable(false),
        ..Default::default()
    };
    eframe::run_native(
        "IronJaw lock demo",
        options,
        Box::new(move |cc| {
            theme::apply(&cc.egui_ctx);
            Ok(Box::new(Demo { status }))
        }),
    )
}
