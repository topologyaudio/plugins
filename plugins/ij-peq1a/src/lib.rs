#![allow(semicolon_in_expressions_from_non_local_macros)] // upstream vst3-sys vtable macro
//! IronJaw P-EQ 1A: passive tube program EQ.
use ij_dsp::peq1a::{PEq1A, PEq1AParams};
use ij_ui::{params as ip, section, EguiState, Knob, Segmented};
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
    #[persist = "editor"]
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
            editor: ip::editor(940, 375),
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

impl P {
    fn to_dsp(&self, _base: PEq1AParams) -> PEq1AParams {
        const LF: [f64; 4] = [20.0, 30.0, 60.0, 100.0];
        const HF: [f64; 7] = [3.0, 4.0, 5.0, 8.0, 10.0, 12.0, 16.0];
        const HA: [f64; 3] = [5.0, 10.0, 20.0];
        PEq1AParams {
            lf_hz: LF[self.lf.value() as usize],
            lf_boost: self.lf_boost.value() as f64,
            lf_atten: self.lf_atten.value() as f64,
            hf_khz: HF[self.hf.value() as usize],
            hf_boost: self.hf_boost.value() as f64,
            hf_bandwidth: self.hf_q.value() as f64,
            hf_atten_khz: HA[self.hf_atten_f.value() as usize],
            hf_atten: self.hf_atten.value() as f64,
            output_db: self.output.value() as f64,
        }
    }
}

ij_ui::ij_device_plugin! {
    plugin: PEq1APlugin, params: P, dsp: PEq1A, dsp_params: PEq1AParams,
    name: "IronJaw P-EQ 1A", tag: "Program EQ", blurb: "Passive tube program equalizer. Tube make-up stage and output transformer modeled.", clap_id: "com.ironjawaudio.peq1a", description: "Passive tube program equalizer",
    vst3_id: b"IronjawIJPEq1A01", clap_features: [ClapFeature::Equalizer], vst3_categories: [Vst3SubCategory::Eq],
    body: |ui, s, p| {
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = ij_ui::theme::GAP;
            section(ui, "Low Frequency", |ui| {
                ui.vertical(|ui| {
                    Segmented::new(&p.lf, s).label("Freq (Hz)").width(246.0).show(ui);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = ij_ui::theme::GAP;
                        Knob::new(&p.lf_boost, s).label("Boost").big().show(ui);
                        Knob::new(&p.lf_atten, s).label("Atten").big().show(ui);
                    });
                });
            });
            section(ui, "High Frequency", |ui| {
                ui.vertical(|ui| {
                    Segmented::new(&p.hf, s).label("Freq (Hz)").width(300.0).show(ui);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = ij_ui::theme::GAP;
                        Knob::new(&p.hf_boost, s).label("Boost").big().show(ui);
                        Knob::new(&p.hf_q, s).label("Bandwidth").show(ui);
                    });
                });
            });
            section(ui, "High Cut + Output", |ui| {
                ui.vertical(|ui| {
                    Segmented::new(&p.hf_atten_f, s).label("Freq (Hz)").width(190.0).show(ui);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = ij_ui::theme::GAP;
                        Knob::new(&p.hf_atten, s).label("Atten").show(ui);
                        Knob::new(&p.output, s).bipolar().show(ui);
                    });
                });
            });
        });
    }
}
