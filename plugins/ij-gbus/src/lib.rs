#![allow(semicolon_in_expressions_from_non_local_macros)] // upstream vst3-sys vtable macro
//! IronJaw G-Bus: console bus compressor. Parameters mirror the C++ IronjawClassics build.
use ij_dsp::gbus::{GBus, GBusParams};
use ij_ui::{params as ip, section, EguiState, Knob, Segmented};
use nih_plug::prelude::*;
use std::sync::Arc;

#[derive(Enum, PartialEq, Clone, Copy)]
enum Attack {
    #[name = "0.1 ms"] A01,
    #[name = "0.3 ms"] A03,
    #[name = "1 ms"] A1,
    #[name = "3 ms"] A3,
    #[name = "10 ms"] A10,
    #[name = "30 ms"] A30,
}
#[derive(Enum, PartialEq, Clone, Copy)]
enum Release {
    #[name = "0.1 s"] R01,
    #[name = "0.3 s"] R03,
    #[name = "0.6 s"] R06,
    #[name = "1.2 s"] R12,
    #[name = "Auto"] Auto,
}
#[derive(Enum, PartialEq, Clone, Copy)]
enum Ratio {
    #[name = "2:1"] R2,
    #[name = "4:1"] R4,
    #[name = "10:1"] R10,
}

#[derive(Params)]
pub struct P {
    #[persist = "editor"]
    editor: Arc<EguiState>,
    #[id = "thresh"] thresh: FloatParam,
    #[id = "makeup"] makeup: FloatParam,
    #[id = "attack"] attack: EnumParam<Attack>,
    #[id = "release"] release: EnumParam<Release>,
    #[id = "ratio"] ratio: EnumParam<Ratio>,
    #[id = "schpf"] schpf: FloatParam,
    #[id = "mix"] mix: FloatParam,
}

impl Default for P {
    fn default() -> Self {
        Self {
            editor: ip::editor(960, 340),
            thresh: ip::db("Threshold", 0.0, -15.0, 15.0),
            makeup: ip::db("Make Up", 0.0, 0.0, 15.0),
            attack: EnumParam::new("Attack", Attack::A1),
            release: EnumParam::new("Release", Release::Auto),
            ratio: EnumParam::new("Ratio", Ratio::R2),
            schpf: ip::centred("SC Filter", 0.0, 0.0, 500.0, 120.0)
                .with_value_to_string(Arc::new(|v| if v < 20.0 { "Off".into() } else { format!("{v:.0} Hz") })),
            mix: ip::percent("Mix", 100.0),
        }
    }
}

impl P {
    fn to_dsp(&self, _base: GBusParams) -> GBusParams {
        const AT: [f64; 6] = [0.1, 0.3, 1.0, 3.0, 10.0, 30.0];
        const RL: [f64; 5] = [0.1, 0.3, 0.6, 1.2, 0.0];
        const RA: [f64; 3] = [2.0, 4.0, 10.0];
        let hpf = self.schpf.value() as f64;
        GBusParams {
            thresh_db: self.thresh.value() as f64,
            makeup_db: self.makeup.value() as f64,
            attack_ms: AT[self.attack.value() as usize],
            release_s: RL[self.release.value() as usize],
            ratio: RA[self.ratio.value() as usize],
            sc_hpf_hz: if hpf < 20.0 { 0.0 } else { hpf },
            mix: self.mix.value() as f64 / 100.0,
        }
    }
}

ij_ui::ij_device_plugin! {
    plugin: GBusPlugin, params: P, dsp: GBus, dsp_params: GBusParams,
    name: "IronJaw G-Bus", tag: "Bus Compressor", blurb: "Console bus compressor. Modeled analog, 4x oversampled detector.", clap_id: "com.ironjawaudio.gbus", description: "Console bus compressor",
    vst3_id: b"IronjawIJGBus001", clap_features: [ClapFeature::Compressor], vst3_categories: [Vst3SubCategory::Dynamics],
    body: |ui, s, p| {
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = ij_ui::theme::GAP;
            section(ui, "Compressor", |ui| {
                Knob::new(&p.thresh, s).bipolar().big().show(ui);
                Knob::new(&p.makeup, s).big().show(ui);
            });
            section(ui, "Timing", |ui| {
                ui.vertical(|ui| {
                    Segmented::new(&p.ratio, s).width(320.0).show(ui);
                    Segmented::new(&p.attack, s).width(320.0).show(ui);
                    Segmented::new(&p.release, s).width(320.0).show(ui);
                });
            });
            section(ui, "Sidechain + Blend", |ui| {
                Knob::new(&p.schpf, s).label("SC HPF").show(ui);
                Knob::new(&p.mix, s).show(ui);
            });
        });
    }
}
