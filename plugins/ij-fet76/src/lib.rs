#![allow(semicolon_in_expressions_from_non_local_macros)] // upstream vst3-sys vtable macro
//! Topology FET-76: FET limiting amplifier.
use ij_dsp::fet76::{Fet76, Fet76Params};
use ij_ui::bench::{probe, ratio_tag, DISPLAY_H};
use ij_ui::{facts, column, group, params as ip, Analysis, EguiState, Knob, Pane, Segmented};
use ij_ui::link::Eff;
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
    // a new key: windows saved in the first layout's size are not restored into this one
    #[persist = "editor-bench"]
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
            editor: ip::editor(960, 540),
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
            input: self.input.eff() as f64 / 10.0,
            output: self.output.eff() as f64 / 10.0,
            attack: self.attack.eff() as f64,
            release: self.release.eff() as f64,
            ratio: RA[self.ratio.eff() as usize],
            mix: self.mix.eff() as f64 / 100.0,
        }
    }
}

/// The static transfer curve of a copy of the model with these settings (probe thread).
fn analyze(p: &Fet76Params, sr: f32) -> Analysis {
    let mut d = Box::<Fet76>::default();
    d.p = *p;
    d.prepare(sr as f64);
    d.set_params(*p);
    d.reset();
    Analysis { transfer: probe::transfer(sr, 0.2, |l, r| d.process(l, r)), ..Default::default() }
}

ij_ui::ij_device_plugin! {
    plugin: Fet76Plugin, params: P, dsp: Fet76, dsp_params: Fet76Params,
    name: "Topology FET-76", tag: "FET Limiter", blurb: "FET limiting amplifier. JFET gain cell and feedback detector modeled.", clap_id: "com.ironjawaudio.fet76", description: "FET limiting amplifier",
    vst3_id: b"IronjawIJFet7601", clap_features: [ClapFeature::Compressor, ClapFeature::Limiter], vst3_categories: [Vst3SubCategory::Dynamics],
    display_h: DISPLAY_H,
    display: |p| vec![Pane::Transfer { tag: ratio_tag(&p.ratio) }, Pane::GrHistory, Pane::Levels],
    strip: |ui, s, p| {
        group(ui, |ui| {
            Knob::new(&p.input, s).dial().show(ui);
            Knob::new(&p.output, s).dial().show(ui);
        });
        group(ui, |ui| {
            Knob::new(&p.attack, s).dial().scale(7, 5, 1).show(ui);
            Knob::new(&p.release, s).dial().scale(7, 5, 1).show(ui);
        });
        group(ui, |ui| {
            column(ui, 236.0, |ui| {
                Segmented::new(&p.ratio, s).show(ui);
                ui.add_space(14.0);
                facts(ui, &[("Detector", "feedback"), ("Oversampling", "4×")]);
            });
            ui.add_space(12.0);
            Knob::new(&p.mix, s).dial().show(ui);
        });
    },
    analyze: analyze
}
