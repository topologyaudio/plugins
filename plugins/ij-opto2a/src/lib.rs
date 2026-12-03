#![allow(semicolon_in_expressions_from_non_local_macros)] // upstream vst3-sys vtable macro
//! IronJaw Opto-2A: optical tube leveling amplifier.
use ij_dsp::opto2a::{Opto2A, Opto2AParams};
use ij_ui::{params as ip, section, EguiState, Knob, Segmented};
use nih_plug::prelude::*;
use std::sync::Arc;

#[derive(Enum, PartialEq, Clone, Copy)]
enum Mode {
    #[name = "Compress"] Compress,
    #[name = "Limit"] Limit,
}

#[derive(Params)]
pub struct P {
    #[persist = "editor"]
    editor: Arc<EguiState>,
    #[id = "pr"] pr: FloatParam,
    #[id = "gain"] gain: FloatParam,
    #[id = "mode"] mode: EnumParam<Mode>,
    #[id = "emphasis"] emphasis: FloatParam,
    #[id = "mix"] mix: FloatParam,
}

impl Default for P {
    fn default() -> Self {
        Self {
            editor: ip::editor(720, 345),
            pr: ip::dial("Peak Reduction", 40.0, 0.0, 100.0).with_value_to_string(formatters::v2s_f32_rounded(0)),
            gain: ip::dial("Gain", 40.0, 0.0, 100.0).with_value_to_string(formatters::v2s_f32_rounded(0)),
            mode: EnumParam::new("Mode", Mode::Compress),
            emphasis: ip::dial("Emphasis", 0.0, 0.0, 100.0).with_value_to_string(formatters::v2s_f32_rounded(0)),
            mix: ip::percent("Mix", 100.0),
        }
    }
}

impl P {
    fn to_dsp(&self, _base: Opto2AParams) -> Opto2AParams {
        Opto2AParams {
            peak_reduction: self.pr.value() as f64,
            gain: self.gain.value() as f64,
            limit: self.mode.value() == Mode::Limit,
            emphasis: self.emphasis.value() as f64,
            mix: self.mix.value() as f64 / 100.0,
        }
    }
}

ij_ui::ij_device_plugin! {
    plugin: Opto2APlugin, params: P, dsp: Opto2A, dsp_params: Opto2AParams,
    name: "IronJaw Opto-2A", tag: "Opto Leveler", blurb: "Optical tube leveling amplifier. Opto cell memory and tube output modeled.", clap_id: "com.ironjawaudio.opto2a", description: "Optical tube leveling amplifier",
    vst3_id: b"IronjawIJOpto2A1", clap_features: [ClapFeature::Compressor], vst3_categories: [Vst3SubCategory::Dynamics],
    body: |ui, s, p| {
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = ij_ui::theme::GAP;
            section(ui, "Leveling", |ui| {
                Knob::new(&p.gain, s).big().show(ui);
                Knob::new(&p.pr, s).big().show(ui);
            });
            section(ui, "Detector", |ui| {
                ui.vertical(|ui| {
                    Segmented::new(&p.mode, s).width(180.0).show(ui);
                    Knob::new(&p.emphasis, s).show(ui);
                });
            });
            section(ui, "Blend", |ui| {
                Knob::new(&p.mix, s).show(ui);
            });
        });
    }
}
