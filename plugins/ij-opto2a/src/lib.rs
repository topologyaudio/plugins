#![allow(semicolon_in_expressions_from_non_local_macros)] // upstream vst3-sys vtable macro
//! Topology Opto-2A: optical tube leveling amplifier.
use ij_dsp::opto2a::{Opto2A, Opto2AParams};
use ij_ui::bench::{probe, ratio_tag, DISPLAY_H};
use ij_ui::{column, group, params as ip, Analysis, EguiState, Knob, Pane, Segmented};
use ij_ui::link::Eff;
use nih_plug::prelude::*;
use std::sync::Arc;

#[derive(Enum, PartialEq, Clone, Copy)]
enum Mode {
    #[name = "Compress"] Compress,
    #[name = "Limit"] Limit,
}

#[derive(Params)]
pub struct P {
    // a new key: windows saved in the first layout's size are not restored into this one
    #[persist = "editor-bench"]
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
            editor: ip::editor(960, 540),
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
            peak_reduction: self.pr.eff() as f64,
            gain: self.gain.eff() as f64,
            limit: self.mode.eff() == Mode::Limit,
            emphasis: self.emphasis.eff() as f64,
            mix: self.mix.eff() as f64 / 100.0,
        }
    }
}

/// The static transfer curve of a copy of the model with these settings (probe thread).
fn analyze(p: &Opto2AParams, sr: f32) -> Analysis {
    let mut d = Box::<Opto2A>::default();
    d.p = *p;
    d.prepare(sr as f64);
    d.set_params(*p);
    d.reset();
    Analysis { transfer: probe::transfer(sr, 0.6, |l, r| d.process(l, r)), ..Default::default() }
}

ij_ui::ij_device_plugin! {
    plugin: Opto2APlugin, params: P, dsp: Opto2A, dsp_params: Opto2AParams,
    name: "Topology Opto-2A", tag: "Opto Leveler", blurb: "Optical tube leveling amplifier. Opto cell memory and tube output modeled.", clap_id: "com.ironjawaudio.opto2a", description: "Optical tube leveling amplifier",
    vst3_id: b"IronjawIJOpto2A1", clap_features: [ClapFeature::Compressor], vst3_categories: [Vst3SubCategory::Dynamics],
    display_h: DISPLAY_H,
    display: |p| vec![Pane::Transfer { tag: ratio_tag(&p.mode) }, Pane::GrHistory, Pane::Levels],
    strip: |ui, s, p| {
        group(ui, |ui| {
            Knob::new(&p.gain, s).dial().show(ui);
            Knob::new(&p.pr, s).dial().show(ui);
        });
        group(ui, |ui| {
            column(ui, 180.0, |ui| {
                Segmented::new(&p.mode, s).width(180.0).show(ui);
            });
            ui.add_space(12.0);
            Knob::new(&p.emphasis, s).dial().show(ui);
        });
        group(ui, |ui| {
            Knob::new(&p.mix, s).dial().show(ui);
        });
    },
    analyze: analyze
}
