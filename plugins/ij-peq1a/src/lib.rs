#![allow(semicolon_in_expressions_from_non_local_macros)] // upstream vst3-sys vtable macro
//! Topology P-EQ 1A: passive tube program EQ.
use ij_dsp::peq1a::{PEq1A, PEq1AParams};
use ij_ui::bench::probe;
use ij_ui::{column, group, params as ip, row, Analysis, EguiState, Knob, Marker, Pane, Segmented};
use ij_ui::link::Eff;
use nih_plug::prelude::*;
use std::sync::Arc;

#[derive(Enum, PartialEq, Clone, Copy)]
enum Lf {
    #[name = "20"] F20,
    #[name = "30"] F30,
    #[name = "60"] F60,
    #[name = "100"] F100,
}
#[derive(Enum, PartialEq, Clone, Copy)]
enum Hf {
    #[name = "3k"] F3,
    #[name = "4k"] F4,
    #[name = "5k"] F5,
    #[name = "8k"] F8,
    #[name = "10k"] F10,
    #[name = "12k"] F12,
    #[name = "16k"] F16,
}
#[derive(Enum, PartialEq, Clone, Copy)]
enum HfAtten {
    #[name = "5k"] F5,
    #[name = "10k"] F10,
    #[name = "20k"] F20,
}

#[derive(Params)]
pub struct P {
    // a new key: windows saved in the first layout's size are not restored into this one
    #[persist = "editor-bench"]
    editor: Arc<EguiState>,
    #[id = "lf"] lf: EnumParam<Lf>,
    #[id = "lfboost"] lf_boost: FloatParam,
    #[id = "lfatten"] lf_atten: FloatParam,
    #[id = "hf"] hf: EnumParam<Hf>,
    #[id = "hfboost"] hf_boost: FloatParam,
    #[id = "hfq"] hf_q: FloatParam,
    #[id = "hfattenf"] hf_atten_f: EnumParam<HfAtten>,
    #[id = "hfatten"] hf_atten: FloatParam,
    #[id = "output"] output: FloatParam,
}

impl Default for P {
    fn default() -> Self {
        Self {
            editor: ip::editor(960, 556),
            lf: EnumParam::new("Low Freq (Hz)", Lf::F60),
            lf_boost: ip::dial("LF Boost", 0.0, 0.0, 10.0),
            lf_atten: ip::dial("LF Atten", 0.0, 0.0, 10.0),
            hf: EnumParam::new("High Freq (Hz)", Hf::F8),
            hf_boost: ip::dial("HF Boost", 0.0, 0.0, 10.0),
            hf_q: ip::dial("Bandwidth", 5.0, 0.0, 10.0),
            hf_atten_f: EnumParam::new("Atten Freq (Hz)", HfAtten::F10),
            hf_atten: ip::dial("HF Atten", 0.0, 0.0, 10.0),
            output: ip::db("Output", 0.0, -12.0, 12.0),
        }
    }
}

const LF: [f64; 4] = [20.0, 30.0, 60.0, 100.0];
const HF: [f64; 7] = [3.0, 4.0, 5.0, 8.0, 10.0, 12.0, 16.0];
const HA: [f64; 3] = [5.0, 10.0, 20.0];

impl P {
    fn to_dsp(&self, _base: PEq1AParams) -> PEq1AParams {
        PEq1AParams {
            lf_hz: LF[self.lf.eff() as usize],
            lf_boost: self.lf_boost.eff() as f64,
            lf_atten: self.lf_atten.eff() as f64,
            hf_khz: HF[self.hf.eff() as usize],
            hf_boost: self.hf_boost.eff() as f64,
            hf_bandwidth: self.hf_q.eff() as f64,
            hf_atten_khz: HA[self.hf_atten_f.eff() as usize],
            hf_atten: self.hf_atten.eff() as f64,
            output_db: self.output.eff() as f64,
        }
    }
}

/// Small-signal response of a copy of the model with these settings (probe thread).
fn response_of(p: &PEq1AParams, sr: f32) -> Vec<[f32; 2]> {
    let mut d = Box::<PEq1A>::default();
    d.p = *p;
    d.prepare(sr as f64);
    d.set_params(*p);
    d.reset();
    probe::response(sr, 120, |l, r| d.process(l, r))
}

/// The whole response, and the low boost and low attenuation each on their own (they overlap,
/// which is the point of this equalizer).
fn analyze(p: &PEq1AParams, sr: f32) -> Analysis {
    let flat = PEq1AParams { lf_boost: 0.0, lf_atten: 0.0, hf_boost: 0.0, hf_atten: 0.0, ..*p };
    let mut components = Vec::new();
    if p.lf_boost > 0.05 && p.lf_atten > 0.05 {
        components.push(response_of(&PEq1AParams { lf_boost: p.lf_boost, ..flat }, sr));
        components.push(response_of(&PEq1AParams { lf_atten: p.lf_atten, ..flat }, sr));
    }
    Analysis { response: response_of(p, sr), components, ..Default::default() }
}

ij_ui::ij_device_plugin! {
    plugin: PEq1APlugin, params: P, dsp: PEq1A, dsp_params: PEq1AParams,
    name: "Topology P-EQ 1A", tag: "Program EQ", blurb: "Passive tube program equalizer. Tube make-up stage and output transformer modeled.", clap_id: "com.ironjawaudio.peq1a", description: "Passive tube program equalizer",
    vst3_id: b"IronjawIJPEq1A01", clap_features: [ClapFeature::Equalizer], vst3_categories: [Vst3SubCategory::Eq],
    display_h: 228.0,
    display: |p| {
        let (lf, hf, ha) = (LF[p.lf.eff() as usize] as f32, HF[p.hf.eff() as usize] as f32, HA[p.hf_atten_f.eff() as usize] as f32);
        let markers = vec![
            Marker { hz: lf, label: format!("LF {lf:.0} Hz"), active: p.lf_boost.eff() > 0.05 || p.lf_atten.eff() > 0.05 },
            Marker { hz: hf * 1000.0, label: format!("HF {hf:.0} kHz"), active: p.hf_boost.eff() > 0.05 },
            Marker { hz: ha * 1000.0, label: format!("CUT {ha:.0} kHz"), active: p.hf_atten.eff() > 0.05 },
        ];
        vec![Pane::Response { markers, range_db: 18.0, legend: Some("LF boost, LF atten".into()) }, Pane::Levels]
    },
    strip: |ui, s, p| {
        group(ui, |ui| {
            column(ui, 248.0, |ui| {
                Segmented::new(&p.lf, s).label("Low frequency · Hz").show(ui);
                row(ui, |ui| {
                    Knob::new(&p.lf_boost, s).label("Boost").dial().show(ui);
                    Knob::new(&p.lf_atten, s).label("Atten").dial().show(ui);
                });
            });
        });
        group(ui, |ui| {
            column(ui, 276.0, |ui| {
                Segmented::new(&p.hf, s).label("High frequency · Hz").show(ui);
                row(ui, |ui| {
                    Knob::new(&p.hf_boost, s).label("Boost").dial().show(ui);
                    Knob::new(&p.hf_q, s).label("Bandwidth").dial().show(ui);
                });
            });
        });
        group(ui, |ui| {
            column(ui, 130.0, |ui| {
                Segmented::new(&p.hf_atten_f, s).label("High cut · Hz").show(ui);
                Knob::new(&p.hf_atten, s).label("Atten").dial().show(ui);
            });
        });
        group(ui, |ui| {
            column(ui, 124.0, |ui| {
                ui.add_space(46.0);
                Knob::new(&p.output, s).dial().bipolar().scale(5, 6, 1).show(ui);
            });
        });
    },
    analyze: analyze
}
