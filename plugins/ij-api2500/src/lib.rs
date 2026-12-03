#![allow(semicolon_in_expressions_from_non_local_macros)] // upstream vst3-sys vtable macro
//! IronJaw 2500: VCA bus compressor with Thrust, knee and feed-forward / feedback types.
use ij_dsp::api2500::{Api2500, Api2500Params};
use ij_ui::{params as ip, section, EguiState, Knob, Segmented};
use nih_plug::prelude::*;
use std::sync::Arc;

#[derive(Enum, PartialEq, Clone, Copy)]
enum Attack {
    #[name = ".03"] A003,
    #[name = ".1"] A01,
    #[name = ".3"] A03,
    #[name = "1"] A1,
    #[name = "3"] A3,
    #[name = "10"] A10,
    #[name = "30"] A30,
}
#[derive(Enum, PartialEq, Clone, Copy)]
enum Ratio {
    #[name = "1.5"] R15,
    #[name = "2"] R2,
    #[name = "3"] R3,
    #[name = "4"] R4,
    #[name = "6"] R6,
    #[name = "10"] R10,
    #[name = "inf"] Inf,
}
#[derive(Enum, PartialEq, Clone, Copy)]
enum Release {
    #[name = ".05"] R005,
    #[name = ".1"] R01,
    #[name = ".2"] R02,
    #[name = ".5"] R05,
    #[name = "1"] R1,
    #[name = "2"] R2,
    #[name = "Vari"] Vari,
}
#[derive(Enum, PartialEq, Clone, Copy)]
enum Knee {
    #[name = "Soft"] Soft,
    #[name = "Med"] Med,
    #[name = "Hard"] Hard,
}
#[derive(Enum, PartialEq, Clone, Copy)]
enum Thrust {
    #[name = "Norm"] Norm,
    #[name = "Med"] Med,
    #[name = "Loud"] Loud,
}
#[derive(Enum, PartialEq, Clone, Copy)]
enum Type {
    #[name = "New (FF)"] New,
    #[name = "Old (FB)"] Old,
}

#[derive(Params)]
pub struct P {
    #[persist = "editor"]
    editor: Arc<EguiState>,
    #[id = "thresh"] thresh: FloatParam,
    #[id = "attack"] attack: EnumParam<Attack>,
    #[id = "ratio"] ratio: EnumParam<Ratio>,
    #[id = "release"] release: EnumParam<Release>,
    #[id = "vari"] vari: FloatParam,
    #[id = "knee"] knee: EnumParam<Knee>,
    #[id = "thrust"] thrust: EnumParam<Thrust>,
    #[id = "type"] ty: EnumParam<Type>,
    #[id = "gain"] gain: FloatParam,
    #[id = "mix"] mix: FloatParam,
}

impl Default for P {
    fn default() -> Self {
        Self {
            editor: ip::editor(920, 440),
            thresh: ip::db("Threshold", -10.0, -20.0, 10.0),
            attack: EnumParam::new("Attack (ms)", Attack::A1),
            ratio: EnumParam::new("Ratio", Ratio::R4),
            release: EnumParam::new("Release (s)", Release::R02),
            vari: ip::centred("Release Vari", 0.5, 0.05, 3.0, 0.5)
                .with_unit(" s")
                .with_value_to_string(formatters::v2s_f32_rounded(2)),
            knee: EnumParam::new("Knee", Knee::Hard),
            thrust: EnumParam::new("Thrust", Thrust::Norm),
            ty: EnumParam::new("Type", Type::New),
            gain: ip::db("Gain", 0.0, 0.0, 24.0),
            mix: ip::percent("Mix", 100.0),
        }
    }
}

impl P {
    fn to_dsp(&self, _base: Api2500Params) -> Api2500Params {
        const AT: [f64; 7] = [0.03, 0.1, 0.3, 1.0, 3.0, 10.0, 30.0];
        const RA: [f64; 7] = [1.5, 2.0, 3.0, 4.0, 6.0, 10.0, 1000.0];
        const RL: [f64; 6] = [0.05, 0.1, 0.2, 0.5, 1.0, 2.0];
        let rel = self.release.value();
        Api2500Params {
            thresh: self.thresh.value() as f64,
            attack_ms: AT[self.attack.value() as usize],
            ratio: RA[self.ratio.value() as usize],
            release_s: if rel == Release::Vari { -(self.vari.value() as f64) } else { RL[rel as usize] },
            knee: self.knee.value() as i32,
            thrust: self.thrust.value() as i32,
            old_fb: self.ty.value() == Type::Old,
            gain_db: self.gain.value() as f64,
            mix: self.mix.value() as f64 / 100.0,
        }
    }
}

ij_ui::ij_device_plugin! {
    plugin: Api2500Plugin, params: P, dsp: Api2500, dsp_params: Api2500Params,
    name: "IronJaw 2500", tag: "VCA Bus Compressor", blurb: "VCA bus compressor with Thrust. Feed-forward and feedback topologies modeled.", clap_id: "com.ironjawaudio.vca2500", description: "VCA bus compressor with Thrust",
    vst3_id: b"IronjawIJ2500001", clap_features: [ClapFeature::Compressor], vst3_categories: [Vst3SubCategory::Dynamics],
    body: |ui, s, p| {
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = ij_ui::theme::GAP;
            section(ui, "Level", |ui| {
                ui.vertical(|ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = ij_ui::theme::GAP;
                        Knob::new(&p.thresh, s).big().show(ui);
                        Knob::new(&p.gain, s).big().show(ui);
                    });
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = ij_ui::theme::GAP;
                        ui.add_space(14.0);
                        Knob::new(&p.vari, s).label("Vari Release").show(ui);
                        ui.add_space(14.0);
                        Knob::new(&p.mix, s).show(ui);
                    });
                });
            });
            section(ui, "Dynamics", |ui| {
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 14.0;
                    Segmented::new(&p.ratio, s).width(300.0).show(ui);
                    Segmented::new(&p.attack, s).width(300.0).show(ui);
                    Segmented::new(&p.release, s).width(300.0).show(ui);
                });
            });
            section(ui, "Tone", |ui| {
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 14.0;
                    Segmented::new(&p.knee, s).width(170.0).show(ui);
                    Segmented::new(&p.thrust, s).width(170.0).show(ui);
                    Segmented::new(&p.ty, s).width(170.0).show(ui);
                });
            });
        });
    }
}
