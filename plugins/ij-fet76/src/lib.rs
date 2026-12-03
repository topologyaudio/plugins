#![allow(semicolon_in_expressions_from_non_local_macros)] // upstream vst3-sys vtable macro
//! IronJaw FET-76: FET limiting amplifier.
use ij_dsp::fet76::{Fet76, Fet76Params};
use ij_ui::{params as ip, section, EguiState, Knob, Segmented};
use nih_plug::prelude::*;
use std::sync::Arc;

#[derive(Enum, PartialEq, Clone, Copy)]
enum Ratio {
    #[name = "4"] R4,
    #[name = "8"] R8,
    #[name = "12"] R12,
    #[name = "20"] R20,
    #[name = "All"] All,
    #[name = "Off"] Off,
}

#[derive(Params)]
pub struct P {
    #[persist = "editor"]
    editor: Arc<EguiState>,
    #[id = "input"] input: FloatParam,
    #[id = "output"] output: FloatParam,
    #[id = "attack"] attack: FloatParam,
    #[id = "release"] release: FloatParam,
    #[id = "ratio"] ratio: EnumParam<Ratio>,
    #[id = "mix"] mix: FloatParam,
}

impl Default for P {
    fn default() -> Self {
        Self {
            editor: ip::editor(890, 345),
            input: ip::dial("Input", 5.0, 0.0, 10.0),
            output: ip::dial("Output", 5.0, 0.0, 10.0),
            attack: ip::dial("Attack", 4.0, 1.0, 7.0),
            release: ip::dial("Release", 4.0, 1.0, 7.0),
            ratio: EnumParam::new("Ratio", Ratio::R4),
            mix: ip::percent("Mix", 100.0),
        }
    }
}

impl P {
    fn to_dsp(&self, _base: Fet76Params) -> Fet76Params {
        const RA: [i32; 6] = [4, 8, 12, 20, 420, 0];
        Fet76Params {
            input: self.input.value() as f64 / 10.0,
            output: self.output.value() as f64 / 10.0,
            attack: self.attack.value() as f64,
            release: self.release.value() as f64,
            ratio: RA[self.ratio.value() as usize],
            mix: self.mix.value() as f64 / 100.0,
        }
    }
}

ij_ui::ij_device_plugin! {
    plugin: Fet76Plugin, params: P, dsp: Fet76, dsp_params: Fet76Params,
    name: "IronJaw FET-76", tag: "FET Limiter", blurb: "FET limiting amplifier. JFET gain cell and class A output stage modeled.", clap_id: "com.ironjawaudio.fet76", description: "FET limiting amplifier",
    vst3_id: b"IronjawIJFet7601", clap_features: [ClapFeature::Compressor, ClapFeature::Limiter], vst3_categories: [Vst3SubCategory::Dynamics],
    body: |ui, s, p| {
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = ij_ui::theme::GAP;
            section(ui, "Gain", |ui| {
                Knob::new(&p.input, s).big().show(ui);
                Knob::new(&p.output, s).big().show(ui);
            });
            section(ui, "Timing", |ui| {
                Knob::new(&p.attack, s).show(ui);
                Knob::new(&p.release, s).show(ui);
            });
            section(ui, "Ratio + Blend", |ui| {
                ui.vertical(|ui| {
                    Segmented::new(&p.ratio, s).width(250.0).show(ui);
                    Knob::new(&p.mix, s).show(ui);
                });
            });
        });
    }
}
